//! The keeper registry: shells that survive the app, and how the next
//! instance adopts them.
//!
//! A local shell is handed to a `rune-term-keeper` at exit, which holds the
//! master and serves it to the next instance. `adopt_all` scans the registry
//! at startup; `hand_over_fd` spawns the keeper at exit.

use std::fs::{self, File};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use etcetera::BaseStrategy;
use rune_term_keeper::{recv_master, send_fd};

use term_vt::SurfaceId;

use crate::chrome::{Leaf, LeafId, Node, Tab, TabStatus, PANE_MARK};
use crate::delegate;
use crate::model::Model;
use crate::split::Axis;

/// One shell a keeper holds: `fd` is the master, `blob` the output it read
/// while waiting for the next instance.
pub(crate) struct Adopted {
    pub(crate) fd: File,
    pub(crate) shell: u32,
    pub(crate) profile: Option<String>,
    /// The tab title and status the shell last showed.
    pub(crate) title: String,
    pub(crate) status: Option<TabStatus>,
    /// Terminal mode bits, so mouse and scroll control survive the restart.
    pub(crate) mode: u32,
    /// Whether this pane's tab was active when the app handed over.
    pub(crate) active: bool,
    /// The tab's position in the strip when the app handed over.
    pub(crate) index: usize,
    /// The window the tab was in when the app handed over.
    pub(crate) window: usize,
    /// This pane's leaf id in its tab's split tree.
    pub(crate) leaf: u32,
    /// The tab's split tree, encoded: a leaf is its saved leaf id, a split
    /// its axis and two children, as `H(1,2)`.
    pub(crate) tree: String,
    /// The grid the old instance showed, including scrollback.
    pub(crate) scrollback: Vec<u8>,
    /// How far the viewport was scrolled back when the app handed over.
    pub(crate) offset: usize,
    pub(crate) winsize: Winsize,
    /// The dimensions the dump was written at; the replay surface is
    /// created at these, not at the pty's winsize.
    pub(crate) grid: (u16, u16),
    pub(crate) blob: Vec<u8>,
    /// The keeper's side of the connection, acked once the surface is
    /// restored: until then the keeper still owns the shell and may serve
    /// another adopter.
    pub(crate) ack: Option<UnixStream>,
}

/// The shape of a tab's split tree with the surfaces stripped: a leaf is
/// its saved leaf id, a split its axis and two children.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Shape {
    Leaf(u32),
    Split(Axis, Box<Shape>, Box<Shape>),
}

/// Encode a tab's root for the keepers: leaves carry only digits, splits
/// their axis and children, as `H(1,V(2,3))`.
pub(crate) fn encode_shape(node: &Node) -> String {
    match node {
        Node::Leaf(leaf) => leaf.id.0.to_string(),
        Node::Split { axis, left, right } => format!(
            "{}({},{})",
            match axis {
                Axis::Horizontal => 'H',
                Axis::Vertical => 'V',
            },
            encode_shape(left),
            encode_shape(right)
        ),
    }
}

/// Decode an encoded shape. Anything malformed is `None`.
pub(crate) fn decode_shape(text: &str) -> Option<Shape> {
    struct Parser<'a> {
        bytes: &'a [u8],
        pos: usize,
    }
    impl Parser<'_> {
        fn expect(&mut self, byte: u8) -> Option<()> {
            if self.bytes.get(self.pos) == Some(&byte) {
                self.pos += 1;
                Some(())
            } else {
                None
            }
        }
        fn shape(&mut self) -> Option<Shape> {
            match self.bytes.get(self.pos)? {
                b'H' | b'V' => {
                    let axis = if self.bytes[self.pos] == b'H' {
                        Axis::Horizontal
                    } else {
                        Axis::Vertical
                    };
                    self.pos += 1;
                    self.expect(b'(')?;
                    let left = self.shape()?;
                    self.expect(b',')?;
                    let right = self.shape()?;
                    self.expect(b')')?;
                    Some(Shape::Split(axis, Box::new(left), Box::new(right)))
                }
                _ => {
                    let start = self.pos;
                    while matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
                        self.pos += 1;
                    }
                    if self.pos == start {
                        return None;
                    }
                    let digits = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
                    digits.parse().ok().map(Shape::Leaf)
                }
            }
        }
    }
    let mut parser = Parser {
        bytes: text.as_bytes(),
        pos: 0,
    };
    let shape = parser.shape()?;
    (parser.pos == text.len()).then_some(shape)
}

impl Shape {
    /// How many leaves survive.
    pub(crate) fn leaves(&self) -> usize {
        match self {
            Shape::Leaf(_) => 1,
            Shape::Split(_, left, right) => left.leaves() + right.leaves(),
        }
    }

    /// Drop the leaves the keepers did not keep; a split with one side gone
    /// collapses to the other, an empty one to nothing.
    pub(crate) fn pruned(&self, kept: &std::collections::BTreeSet<u32>) -> Option<Shape> {
        match self {
            Shape::Leaf(id) => kept.contains(id).then(|| self.clone()),
            Shape::Split(axis, left, right) => match (left.pruned(kept), right.pruned(kept)) {
                (Some(left), Some(right)) => {
                    Some(Shape::Split(*axis, Box::new(left), Box::new(right)))
                }
                (Some(one), None) | (None, Some(one)) => Some(one),
                (None, None) => None,
            },
        }
    }
}

type Winsize = (u16, u16, u16, u16);

/// How long an adoption waits for the keeper to answer.
const ADOPT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long one keeper may take across retries before it is given up on.
const ADOPT_BUDGET: Duration = Duration::from_secs(15);

/// How long the fields wait for more after their first line. An old keeper
/// sends no terminator and then waits for the ack, so silence ends it.
const FIELD_TIMEOUT: Duration = Duration::from_millis(250);

/// The CLI asked for the handover (`--handover` or `rune-term-ctl handover`);
/// default off.
static REQUESTED: AtomicBool = AtomicBool::new(false);

/// Marker the flip writes so the next launch adopts the keepers; a ctl flip
/// sticks across instances.
const HANDOVER_MARKER: &str = "handover.on";

pub(crate) fn set_requested(on: bool) {
    REQUESTED.store(on, Ordering::Relaxed);
    if on {
        if !keeper_found() {
            eprintln!(
                "rune-term: the shell keeper was not found; the handover will not happen at exit"
            );
        }
        if let Some(dir) = keepers_dir() {
            let _ = fs::create_dir_all(&dir);
            let _ = File::create(dir.join(HANDOVER_MARKER));
        }
    }
}

/// Whether the keeper is findable now: a file next to the running tree, or
/// the bare name on PATH.
fn keeper_found() -> bool {
    let exe = keeper_exe();
    if exe.is_file() {
        return true;
    }
    exe.to_str() == Some("rune-term-keeper") && path_has("rune-term-keeper")
}

fn path_has(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(paths.as_os_str()).any(|dir| dir.join(name).is_file())
    })
}

pub(crate) fn requested() -> bool {
    REQUESTED.load(Ordering::Relaxed)
        || keepers_dir().is_some_and(|dir| dir.join(HANDOVER_MARKER).is_file())
}

/// The shells waiting for the next instance.
pub(crate) fn adopt_all(dir: &Path) -> Vec<Adopted> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut socks: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|sock| sock.extension().and_then(|ext| ext.to_str()) == Some("sock"))
        .collect();
    socks.sort();
    // Each keeper is independent, so they are adopted at once: a slow one
    // costs one timeout, not one per pane.
    let adopted: Vec<Option<Adopted>> = std::thread::scope(|scope| {
        let handles: Vec<_> = socks
            .iter()
            .map(|sock| {
                scope.spawn(move || {
                    // A keeper that is slow to answer is retried while its
                    // socket exists; one that is gone is not waited for.
                    let started = std::time::Instant::now();
                    let mut wait = Duration::from_millis(50);
                    loop {
                        if let Some(adopted) = connect_and_adopt(sock) {
                            return Some(adopted);
                        }
                        if !sock.exists() || started.elapsed() >= ADOPT_BUDGET {
                            eprintln!(
                                "rune-term: no answer from {}; not adopting it",
                                sock.display()
                            );
                            return None;
                        }
                        std::thread::sleep(wait);
                        wait = (wait * 2).min(Duration::from_millis(500));
                    }
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().ok().flatten())
            .collect()
    });
    adopted.into_iter().flatten().collect()
}

/// The shells the previous instance handed over, as panes of this one.
pub(crate) fn adopt(model: &mut Model) {
    let Some(dir) = keepers_dir() else {
        return;
    };
    let mut all = adopt_all(&dir);

    // Panes of one tab share its window, index and shape; within a window the
    // strip order follows the index, and windows come in id order.
    all.sort_by_key(|ad| (ad.window, ad.index));
    let mut groups: Vec<Vec<Adopted>> = Vec::new();
    for ad in all {
        match groups.last_mut() {
            Some(group)
                if group[0].window == ad.window
                    && group[0].index == ad.index
                    && group[0].tree == ad.tree =>
            {
                group.push(ad);
            }
            _ => groups.push(vec![ad]),
        }
    }
    let active_shell: Option<u32> = groups
        .iter()
        .flatten()
        .find(|ad| ad.active)
        .map(|ad| ad.shell);

    // (the surface a tab sorts by, the shell focused in it)
    let mut order: Vec<(SurfaceId, Option<u32>)> = Vec::new();
    // Each restored tab's first surface and strip index, for the settle pass.
    let mut restore: Vec<(SurfaceId, usize)> = Vec::new();
    for (at, mut group) in groups.into_iter().enumerate() {
        let initial = at == 0;
        // The keeper records the window the tab was in, but until Rune can
        // open a second window that paints (shared windows have no compositor
        // at the pin), every kept tab comes back to the primary window.
        let saved_window = 0;
        let focused_shell = group.iter().find(|ad| ad.active).map(|ad| ad.shell);
        let shape = group
            .iter()
            .find_map(|ad| decode_shape(&ad.tree))
            .and_then(|shape| {
                let kept: std::collections::BTreeSet<u32> =
                    group.iter().map(|ad| ad.leaf).collect();
                shape.pruned(&kept)
            });

        // One pane — an unsplit tab, or the only keeper that survived. The
        // first group takes the model's bare first tab, the rest open as
        // tabs of their own.
        let single = !matches!(&shape, Some(shape) if shape.leaves() > 1);
        if single {
            let mut first_pane = true;
            while let Some(ad) = group.pop() {
                let shell = ad.shell;
                let index = ad.index;
                let initial_pane = initial && first_pane && model.terminal.focus_primary().is_none();
                first_pane = false;
                if initial_pane {
                    let profile = ad.profile.clone();
                    let title = ad.title.clone();
                    let status = ad.status.clone();
                    let id = delegate::open_adopted(model, PANE_MARK, ad);
                    order.push((id, focused_shell));
                    if index != usize::MAX {
                        restore.push((id, index));
                    }
                    crate::chrome_view::attach_initial(model, 0, id);
                    let active = model.active(0);
                    if let Some(tab) = model.window_mut(0).and_then(|w| w.tabs.get_mut(active)) {
                        if let Some(profile) = profile {
                            tab.profile = profile;
                        }
                        if !title.is_empty() {
                            tab.title = title;
                        }
                        if status.is_some() {
                            tab.status = status;
                        }
                        tab.mru = Some(id);
                    }
                } else {
                    if let Some(at) = crate::tabs::open_adopted(model, saved_window, ad) {
                        if let Some(tab) = model.window(saved_window).and_then(|w| w.tabs.get(at)) {
                            if let Some(surface) = crate::tabs::surface_of(tab) {
                                order.push((surface, Some(shell)));
                                if index != usize::MAX {
                                    restore.push((surface, index));
                                }
                            }
                        }
                    }
                }
            }
            continue;
        }

        // A split tab: rebuild the tree from the shape. The keepers that
        // died are already pruned from it.
        let shape = shape.expect("a multi-leaf shape");
        let saved_index = group.first().map_or(usize::MAX, |ad| ad.index);
        let mut kept: std::collections::BTreeMap<u32, Adopted> =
            group.drain(..).map(|ad| (ad.leaf, ad)).collect();
        let Some((root, focused_surface)) = open_split(model, &shape, &mut kept, initial) else {
            continue;
        };
        let (title, status, profile) = kept
            .values()
            .next()
            .map(|ad| (ad.title.clone(), ad.status.clone(), ad.profile.clone()))
            .unwrap_or_default();
        let focused_leaf = leaf_at(&root, focused_surface).map(|leaf| leaf.id);
        // The seed tab of the target window takes the rebuilt tree; window 0
        // starts with one, and a window opened for adoption got a copy.
        let seed = model
            .window(saved_window)
            .is_some_and(|w| w.tabs.len() == 1);
        if initial || seed {
            let active = model.active(saved_window);
            let tab = &mut model.window_mut(saved_window).expect("a window").tabs[active];
            tab.root = root;
            tab.mru = Some(focused_surface);
            if let Some(id) = focused_leaf {
                tab.focused = id;
            }
            if let Some(profile) = profile {
                tab.profile = profile;
            }
            if !title.is_empty() {
                tab.title = title;
            }
            if status.is_some() {
                tab.status = status;
            }
        } else {
            let profile =
                profile.unwrap_or_else(|| model.config.default_profile_name().to_string());
            let at = crate::tabs::strip_insert_at(model, saved_window);
            let window = model.window_mut(saved_window).expect("a window");
            window.tabs.insert(
                at,
                Tab {
                    title,
                    profile,
                    root,
                    focused: focused_leaf.expect("the focused leaf"),
                    group: None,
                    window: None,
                    window_name: None,
                    fit: None,
                    status,
                    mru: Some(focused_surface),
                },
            );
            window.active = at;
        }
        order.push((focused_surface, focused_shell));
        let tab_surface = model
            .window(saved_window)
            .and_then(|window| crate::tabs::surface_of(&window.tabs[window.active]));
        if let (Some(surface), true) = (tab_surface, saved_index != usize::MAX) {
            restore.push((surface, saved_index));
        }
    }

    // The tab holding the pane the old instance focused, else where the
    // openings left the selection.
    let surface = match active_shell {
        Some(shell) => order
            .iter()
            .find(|(_, shell_of)| *shell_of == Some(shell))
            .map(|(surface, _)| *surface),
        None => None,
    }
    .or_else(|| {
        model
            .active_tab(0)
            .and_then(|tab| crate::tabs::surface_of(&tab))
    });
    let Some(surface) = surface else {
        return;
    };
    let Some(window) = model.window_of_surface(surface) else {
        return;
    };
    let at = model.window(window).and_then(|window| {
        window
            .tabs
            .iter()
            .position(|tab| crate::tabs::surfaces_of(&tab.root).contains(&surface))
    });
    if let Some(window_state) = model.window_mut(0) {
        window_state.restore = restore;
    }
    if let Some(index) = at {
        model.set_active(window, index);
        if let Some(w) = model.window_mut(window) {
            w.reveal_active = true;
        }
        // The active tab's profile decides the font and theme at startup.
        crate::tabs::apply_active_profile(model, window);
        let target = model
            .tab(window, index)
            .and_then(|tab| crate::tabs::surface_of(&tab))
            .unwrap_or(surface);
        model.terminal.show_focus(target);
    }
}

/// Open every leaf the shape names, each from its keeper; sides whose
/// keepers died are pruned before this. Returns the root and the surface
/// of the pane the old instance focused.
fn open_split(
    model: &mut Model,
    shape: &Shape,
    panes: &mut std::collections::BTreeMap<u32, Adopted>,
    initial: bool,
) -> Option<(Node, SurfaceId)> {
    // The model's bare first tab is replaced, so its leaf id and mark are
    // free for the first leaf to reuse.
    let (mut next_leaf, mut next_mark) = crate::tabs::next_ids(model);
    let mut first = initial;
    let mut focused: Option<SurfaceId> = None;
    let root = build_shape(
        model,
        shape,
        panes,
        &mut first,
        &mut next_leaf,
        &mut next_mark,
        &mut focused,
    )?;
    let surface = focused.or_else(|| crate::tabs::surfaces_of(&root).first().copied());

    fn build_shape(
        model: &mut Model,
        shape: &Shape,
        panes: &mut std::collections::BTreeMap<u32, Adopted>,
        first: &mut bool,
        next_leaf: &mut u32,
        next_mark: &mut u32,
        focused: &mut Option<SurfaceId>,
    ) -> Option<Node> {
        match shape {
            Shape::Leaf(saved) => {
                let was_active = panes.get(saved)?.active;
                let mark = if *first { PANE_MARK } else { *next_mark };
                if *first {
                    *first = false;
                } else {
                    *next_mark += 1;
                }
                let ad = panes.remove(saved)?;
                let surface = delegate::open_adopted(model, mark, ad);
                if was_active {
                    *focused = Some(surface);
                }
                let (cols, rows) = model
                    .terminal
                    .get(surface)
                    .map(|host| (host.cols, host.rows))
                    .unwrap_or((80, 24));
                let id = LeafId(*next_leaf);
                *next_leaf += 1;
                Some(Node::Leaf(Leaf {
                    id,
                    surface,
                    mark,
                    cols,
                    rows,
                }))
            }
            Shape::Split(axis, left, right) => {
                let left = build_shape(model, left, panes, first, next_leaf, next_mark, focused)?;
                let right = build_shape(model, right, panes, first, next_leaf, next_mark, focused)?;
                Some(Node::Split {
                    axis: *axis,
                    left: Box::new(left),
                    right: Box::new(right),
                })
            }
        }
    }
    surface.map(|surface| (root, surface))
}

/// The leaf a surface sits in.
fn leaf_at(node: &Node, surface: SurfaceId) -> Option<&Leaf> {
    match node {
        Node::Leaf(leaf) => (leaf.surface == surface).then_some(leaf),
        Node::Split { left, right, .. } => {
            leaf_at(left, surface).or_else(|| leaf_at(right, surface))
        }
    }
}

/// The longest length-prefixed payload trusted from the keeper, matching
/// its own 64 MiB write cap. A corrupt answer must not become a giant
/// allocation.
const PAYLOAD_CAP: usize = 64 * 1024 * 1024;

/// One length-prefixed payload from the keeper, refused over the cap.
fn read_capped(reader: &mut BufReader<UnixStream>) -> Option<Vec<u8>> {
    let mut len = [0u8; 4];
    reader.read_exact(&mut len).ok()?;
    let n = u32::from_ne_bytes(len) as usize;
    if n > PAYLOAD_CAP {
        return None;
    }
    let mut out = vec![0u8; n];
    reader.read_exact(&mut out).ok()?;
    Some(out)
}

/// The master the keeper sends once its poll accepts the connection.
/// macOS delivers the fd only if it is queued when recvmsg runs, so this
/// retries instead of sleeping a fixed time: the connection being accepted
/// is what we wait for, and the fd follows at once.
fn wait_for_master(sock: RawFd) -> Option<RawFd> {
    let deadline = std::time::Instant::now() + ADOPT_TIMEOUT;
    loop {
        let mut pollfd = libc::pollfd {
            fd: sock,
            events: libc::POLLIN,
            revents: 0,
        };
        // Short slices: a queued fd is taken at once, and the keeper gets a
        // moment to accept between tries.
        let ready = unsafe { libc::poll(&mut pollfd, 1, 20) };
        if ready > 0 {
            if let Some(fd) = recv_master(sock) {
                return Some(fd);
            }
            return None;
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
    }
}

/// The text fields at the end of a keeper's answer, keyed: `key=value` per
/// line. A missing key reads as the default the old positional reader gave
/// it, and a key this version does not know is ignored, so either side may
/// be older.
#[derive(Default)]
struct Fields(std::collections::BTreeMap<String, String>);

impl Fields {
    /// Read to the blank line that ends the section, or to EOF. An old
    /// keeper sends no terminator and waits for the ack, so a quiet stream
    /// ends it too, once the fields every keeper sends have arrived.
    fn read(reader: &mut BufReader<UnixStream>) -> Self {
        let deadline = std::time::Instant::now() + ADOPT_TIMEOUT;
        let mut text = String::new();
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    if line.trim_end_matches(['\r', '\n']).is_empty() {
                        break;
                    }
                    text.push_str(&line);
                    let _ = reader.get_ref().set_read_timeout(Some(FIELD_TIMEOUT));
                }
                Err(err) => {
                    // A timeout can cut a line short; its bytes still belong
                    // to the field they started.
                    text.push_str(&line);
                    if Self::parse(&text).shell().is_some() || std::time::Instant::now() >= deadline
                    {
                        break;
                    }
                    if !matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) {
                        break;
                    }
                }
            }
        }
        Self::parse(&text)
    }

    fn parse(text: &str) -> Self {
        Self(
            text.lines()
                .filter_map(|line| line.split_once('='))
                .map(|(key, value)| (key.to_owned(), value.to_owned()))
                .collect(),
        )
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }

    fn shell(&self) -> Option<u32> {
        self.get("shell")?.trim().parse().ok()
    }

    fn profile(&self) -> Option<String> {
        self.get("profile")
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
    }

    fn title(&self) -> String {
        self.get("title")
            .map(str::trim_end)
            .map(unescape)
            .unwrap_or_default()
    }

    fn status(&self) -> Option<TabStatus> {
        // The status is JSON now; a keeper from before it wrote plain text,
        // which stays the subtitle alone.
        self.get("subtitle")
            .map(str::trim_end)
            .map(unescape)
            .filter(|text| !text.is_empty())
            .map(|text| {
                serde_json::from_str(&text).unwrap_or_else(|_| TabStatus {
                    subtitle: text,
                    ..TabStatus::default()
                })
            })
    }

    fn mode(&self) -> u32 {
        self.get("mode")
            .map(str::trim)
            .and_then(|value| value.parse().ok())
            .unwrap_or_default()
    }

    fn active(&self) -> bool {
        self.get("active").is_some_and(|value| value.trim() == "1")
    }

    fn index(&self) -> usize {
        self.get("index")
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(usize::MAX)
    }

    fn window(&self) -> usize {
        self.get("window")
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or_default()
    }

    fn offset(&self) -> usize {
        self.get("offset")
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or_default()
    }

    fn cols(&self) -> Option<u16> {
        self.get("cols")?.trim().parse().ok()
    }

    fn rows(&self) -> Option<u16> {
        self.get("rows")?.trim().parse().ok()
    }

    fn leaf(&self) -> u32 {
        self.get("leaf")
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or_default()
    }

    fn tree(&self) -> String {
        self.get("tree")
            .map(|value| value.trim().to_owned())
            .unwrap_or_default()
    }
}

/// Connects to a keeper, waiting for it to listen: it binds only after
/// reading the grid the app wrote it, so a fast relaunch can arrive first.
fn connect_when_listening(sock: &Path) -> Option<UnixStream> {
    let deadline = std::time::Instant::now() + ADOPT_TIMEOUT;
    loop {
        match UnixStream::connect(sock) {
            Ok(stream) => return Some(stream),
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => return None,
        }
    }
}

fn connect_and_adopt(sock: &Path) -> Option<Adopted> {
    let stream = connect_when_listening(sock)?;
    stream.set_read_timeout(Some(ADOPT_TIMEOUT)).ok()?;
    let fd = wait_for_master(stream.as_raw_fd())?;
    // Owned from here, so a failed adoption closes the master instead of
    // leaking it; the keeper's dup keeps the shell alive either way.
    let master = unsafe { File::from_raw_fd(fd) };
    let mut reader = BufReader::new(stream);
    let blob = read_capped(&mut reader)?;
    let scrollback = read_capped(&mut reader)?;
    let fields = Fields::read(&mut reader);
    let Some(shell) = fields.shell() else {
        eprintln!("rune-term: the keeper's answer has no shell field; not adopting it");
        return None;
    };
    let winsize = crate::link::winsize_of(fd);
    // The dump's own dimensions, which the replay must match; a keeper
    // from before they were sent falls back to the pty's winsize.
    let grid = match (fields.cols(), fields.rows()) {
        (Some(cols), Some(rows)) if cols > 0 && rows > 0 => (cols, rows),
        _ => (winsize.0, winsize.1),
    };
    Some(Adopted {
        fd: master,
        shell,
        profile: fields.profile(),
        title: fields.title(),
        status: fields.status(),
        mode: fields.mode(),
        active: fields.active(),
        index: fields.index(),
        window: fields.window(),
        leaf: fields.leaf(),
        tree: fields.tree(),
        scrollback,
        offset: fields.offset(),
        winsize,
        grid,
        blob,
        ack: Some(reader.into_inner()),
    })
}

/// Spawn the keeper for `master` at exit: the keeper holds the master while no
/// rune-term runs, and the next instance adopts it from the registry.
/// Keep line-based protocol values safe when a title or status spans lines.
fn escape(value: &str) -> String {
    value
        .replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

pub(crate) fn unescape(value: &str) -> String {
    value
        .replace("%0D", "\r")
        .replace("%0A", "\n")
        .replace("%25", "%")
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn hand_over_fd(
    master: File,
    shell: u32,
    profile: Option<String>,
    title: String,
    subtitle: String,
    mode: u32,
    active: bool,
    index: usize,
    window: usize,
    leaf: u32,
    tree: &str,
    scrollback: &[u8],
    offset: usize,
    grid: (u16, u16),
    dir: &Path,
) {
    if fs::create_dir_all(dir).is_err() {
        eprintln!(
            "rune-term: cannot create the keepers directory {}",
            dir.display()
        );
        return;
    }
    let sock = dir.join(format!("{shell}.sock"));
    let _ = fs::remove_file(&sock);
    let Some((sender, keeper_stdin)) = socketpair() else {
        return;
    };
    let mut sender = unsafe { UnixStream::from_raw_fd(sender) };
    if send_fd(sender.as_raw_fd(), master.as_raw_fd()).is_err() {
        return;
    }
    let mut command = Command::new(keeper_exe());
    command
        .arg("--socket")
        .arg(&sock)
        .arg("--shell")
        .arg(shell.to_string());
    if let Some(profile) = &profile {
        command.arg("--profile").arg(profile);
    }
    command.arg("--title").arg(escape(&title));
    command.arg("--subtitle").arg(escape(&subtitle));
    command.arg("--mode").arg(mode.to_string());
    if active {
        command.arg("--active");
    }
    command.arg("--index").arg(index.to_string());
    command.arg("--window").arg(window.to_string());
    if grid.0 > 0 && grid.1 > 0 {
        command.arg("--cols").arg(grid.0.to_string());
        command.arg("--rows").arg(grid.1.to_string());
    }
    if leaf != 0 {
        command.arg("--leaf").arg(leaf.to_string());
        command.arg("--tree").arg(tree);
    }
    command
        .stdin(Stdio::from(unsafe { OwnedFd::from_raw_fd(keeper_stdin) }))
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Err(err) = command.spawn() {
        eprintln!("rune-term: cannot start the shell keeper: {err}");
        return;
    }
    // The keeper reads the grid from stdin. Writing before it starts would
    // fill the socket buffer and hang fast exit on a large scrollback.
    let _ = sender.write_all(&(scrollback.len() as u32).to_ne_bytes());
    let _ = sender.write_all(scrollback);
    let _ = sender.write_all(&(offset as u32).to_ne_bytes());
    drop(sender);
    // The keeper binds once it has read the grid, and the next instance
    // scans this directory as soon as we exit: without this wait it could
    // miss the shell entirely and leave the keeper holding it forever.
    let deadline = std::time::Instant::now() + ADOPT_TIMEOUT;
    while !sock.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The keepers directory: the user's runtime dir if it has one, else state.
pub(crate) fn keepers_dir() -> Option<PathBuf> {
    let xdg = etcetera::base_strategy::Xdg::new().ok()?;
    Some(
        xdg.runtime_dir()
            .or_else(|| xdg.state_dir())?
            .join("rune-term")
            .join("keepers"),
    )
}

fn socketpair() -> Option<(RawFd, RawFd)> {
    let mut fds = [0 as libc::c_int; 2];
    if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) } < 0 {
        return None;
    }
    Some((fds[0], fds[1]))
}

/// The sibling `rune-term-keeper`, next to the running `rune-term`; a test
/// binary walks up to `target/debug`.
fn keeper_exe() -> PathBuf {
    if let Some(path) = std::env::var_os("CARGO_BIN_EXE_rune-term-keeper") {
        return PathBuf::from(path);
    }
    let mut dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    while let Some(dir_path) = dir {
        let path = dir_path.join("rune-term-keeper");
        if path.is_file() {
            return path;
        }
        dir = dir_path.parent().map(Path::to_path_buf);
    }
    PathBuf::from("rune-term-keeper")
}

#[cfg(test)]
mod tests {
    use super::*;
    /// A full-screen program's saved grid holds its screen and none of the
    /// history behind it, so a restored pane has nothing to scroll. (The
    /// history is read before the switch: the alternate screen reports none.)
    #[test]
    fn an_alt_screen_serializes_without_its_history() {
        let shared = delegate::Shared::new();
        let engine = term_vt::Engine::new(shared.delegate());
        let surface = std::sync::Arc::new(
            engine
                .create_surface(&term_vt::SurfaceDesc::default())
                .unwrap(),
        );
        // More lines than the 24-row default screen holds.
        let many: String = (0..40).map(|n| format!("line-{n}\r\n")).collect();
        surface.inject_output(many.as_bytes());
        surface.inject_output(b"\x1b[?1049hALT-UI\r\n");
        let blob = surface.serialize();
        let restored = std::sync::Arc::new(
            engine
                .create_surface(&term_vt::SurfaceDesc::default())
                .unwrap(),
        );
        restored.inject_output(blob.as_bytes());
        let mut render = term_vt::RenderState::new(&restored);
        render.update();
        assert!(
            (0..render.lines()).any(|line| render.text_row(line).contains("ALT-UI")),
            "the screen comes back"
        );
        assert_eq!(restored.history_size(), 0, "the history does not");
    }

    // scratch: does a PUA icon survive serialize -> fresh surface -> inject?
    #[test]
    fn pua_icon_survives_handover_replay() {
        let shared = delegate::Shared::new();
        let engine = term_vt::Engine::new(shared.delegate());
        let a = std::sync::Arc::new(
            engine
                .create_surface(&term_vt::SurfaceDesc::default())
                .unwrap(),
        );
        a.inject_output("lu_zero in \u{e0a0} master is \u{f0805} v0.1.0\r\n".as_bytes());
        let blob = a.serialize();
        let b = std::sync::Arc::new(
            engine
                .create_surface(&term_vt::SurfaceDesc::default())
                .unwrap(),
        );
        b.inject_output(blob.as_bytes());
        let mut ra = term_vt::RenderState::new(&a);
        let mut rb = term_vt::RenderState::new(&b);
        ra.update();
        rb.update();
        assert_eq!(ra.text_row(0), rb.text_row(0), "text survives");
        assert!(
            ra.text_row(0).contains('\u{e0a0}'),
            "icon char present: {:?}",
            ra.text_row(0)
        );
    }

    #[test]
    fn emoji_clusters_survive_handover_replay() {
        let shared = delegate::Shared::new();
        let engine = term_vt::Engine::new(shared.delegate());
        let a = std::sync::Arc::new(
            engine
                .create_surface(&term_vt::SurfaceDesc::default())
                .unwrap(),
        );
        a.inject_output(
            "flag \u{1f1ee}\u{1f1f9} family \u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467} face \u{1f600}\r\n"
                .as_bytes(),
        );
        let blob = a.serialize();
        let b = std::sync::Arc::new(
            engine
                .create_surface(&term_vt::SurfaceDesc::default())
                .unwrap(),
        );
        b.inject_output(blob.as_bytes());
        let mut ra = term_vt::RenderState::new(&a);
        let mut rb = term_vt::RenderState::new(&b);
        ra.update();
        rb.update();
        assert_eq!(ra.text_row(0), rb.text_row(0), "emoji text survives");
        for column in 0..40 {
            assert_eq!(
                ra.cell_cluster_text(0, column),
                rb.cell_cluster_text(0, column),
                "cluster at column {column}"
            );
        }
    }

    use std::sync::Mutex;

    /// adopt() scans `keepers_dir()`, so a test that points it elsewhere
    /// holds this; the env is process-wide.
    static RUNTIME_DIR: Mutex<()> = Mutex::new(());

    fn within<T>(secs: u64, mut done: impl FnMut() -> Option<T>) -> Option<T> {
        let deadline = std::time::Instant::now() + Duration::from_secs(secs);
        while std::time::Instant::now() < deadline {
            if let Some(value) = done() {
                return Some(value);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }

    /// Takes whatever a test left in its keepers dir when it ends, normally
    /// or through a panic: a keeper nobody adopts holds its shell forever.
    struct Drain {
        dir: PathBuf,
        root: Option<PathBuf>,
        env: Option<Option<std::ffi::OsString>>,
        _runtime: Option<std::sync::MutexGuard<'static, ()>>,
    }

    impl Drain {
        /// Drain a dir the test hands keepers to directly.
        fn dir(dir: PathBuf) -> Self {
            Self {
                dir,
                root: None,
                env: None,
                _runtime: None,
            }
        }

        /// Drain it while `XDG_RUNTIME_DIR` points at `root`, for `adopt()`.
        fn isolated(root: PathBuf, dir: PathBuf) -> Self {
            let runtime = RUNTIME_DIR.lock().unwrap_or_else(|err| err.into_inner());
            let env = std::env::var_os("XDG_RUNTIME_DIR");
            std::env::set_var("XDG_RUNTIME_DIR", &root);
            Self {
                dir,
                root: Some(root),
                env: Some(env),
                _runtime: Some(runtime),
            }
        }
    }

    impl Drop for Drain {
        fn drop(&mut self) {
            if let Ok(entries) = fs::read_dir(&self.dir) {
                let mut socks: Vec<PathBuf> = entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|sock| sock.extension().and_then(|ext| ext.to_str()) == Some("sock"))
                    .collect();
                socks.sort();
                for sock in socks {
                    // The keeper hands over the master and exits; dropping it hangs the shell up.
                    let _ = connect_and_adopt(&sock);
                    let _ = fs::remove_file(&sock);
                }
            }
            if let Some(env) = self.env.take() {
                match env {
                    Some(value) => std::env::set_var("XDG_RUNTIME_DIR", value),
                    None => std::env::remove_var("XDG_RUNTIME_DIR"),
                }
            }
            match self.root.take() {
                Some(root) => {
                    let _ = fs::remove_dir_all(root);
                }
                // `Drain::dir` was given the whole test directory.
                None => {
                    let _ = fs::remove_dir_all(&self.dir);
                }
            }
        }
    }

    /// An adoption that never acks leaves the shell with its keeper, so the
    /// next instance can still take it.
    #[test]
    fn a_keeper_stays_for_a_second_adopter() {
        let dir = std::env::temp_dir().join(format!("rune-term-reack-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let shared = delegate::Shared::new();
        let engine = term_vt::Engine::new(shared.delegate());
        let desc = term_vt::SurfaceDesc {
            shell: Some("/bin/sh".to_owned()),
            ..term_vt::SurfaceDesc::default()
        };
        let surface = std::sync::Arc::new(engine.create_surface(&desc).expect("create surface"));
        let mut link = crate::link::PtyLink::spawn(
            std::sync::Arc::clone(&surface),
            &desc,
            std::sync::Arc::clone(&shared),
        )
        .expect("spawn the shell");
        let (grid, offset) = link.snapshot();
        let dims = link.grid_dims();
        link.stop_reader();
        let (master, shell) = link.hand_over().expect("hand the master over");
        hand_over_fd(
            master,
            shell,
            None,
            String::new(),
            String::new(),
            0,
            false,
            0,
            0,
            1,
            "1",
            grid.as_bytes(),
            offset,
            dims,
            &dir,
        );
        let sock = fs::read_dir(&dir)
            .expect("the keepers dir")
            .flatten()
            .map(|entry| entry.path())
            .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("sock"))
            .expect("the keeper socket");
        // A first adopter takes the master and goes away without its ack.
        {
            let stream = UnixStream::connect(&sock).expect("connect");
            let fd = wait_for_master(stream.as_raw_fd()).expect("the master");
            drop(unsafe { File::from_raw_fd(fd) });
        }
        // The keeper needs a moment to be back in its accept loop.
        std::thread::sleep(Duration::from_millis(100));
        let adopted = within(10, || adopt_all(&dir).pop());
        assert!(adopted.is_some(), "the keeper served a second adopter");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_large_scrollback_does_not_block_hand_over() {
        let dir = std::env::temp_dir().join(format!("rune-term-large-grid-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let _drain = Drain::dir(dir.clone());
        let shared = delegate::Shared::new();
        let engine = term_vt::Engine::new(shared.delegate());
        let desc = term_vt::SurfaceDesc {
            shell: Some("/bin/sh".to_owned()),
            ..term_vt::SurfaceDesc::default()
        };
        let surface = std::sync::Arc::new(engine.create_surface(&desc).expect("create surface"));
        let mut link = crate::link::PtyLink::spawn(
            std::sync::Arc::clone(&surface),
            &desc,
            std::sync::Arc::clone(&shared),
        )
        .expect("spawn the shell");
        for line in 0..10_000 {
            surface.inject_output(format!("line-{line:05}-{}\r\n", "x".repeat(40)).as_bytes());
        }
        let (grid, offset) = link.snapshot();
        let dims = link.grid_dims();
        assert!(
            grid.len() > 64 * 1024,
            "the payload exceeds a socket buffer"
        );
        link.stop_reader();
        let (master, shell) = link.hand_over().expect("hand the master over");
        hand_over_fd(
            master,
            shell,
            None,
            String::new(),
            String::new(),
            0,
            false,
            0,
            0,
            1,
            "1",
            grid.as_bytes(),
            offset,
            dims,
            &dir,
        );
        let adopted = within(5, || adopt_all(&dir).pop());
        assert!(adopted.is_some(), "the keeper answered with a large grid");
    }

    #[test]
    fn restore_mode_reinstates_mouse_and_scroll_control() {
        let shared = delegate::Shared::new();
        let engine = term_vt::Engine::new(shared.delegate());
        let surface = engine
            .create_surface(&term_vt::SurfaceDesc::default())
            .expect("create surface");
        let want = (1 << 3) | (1 << 4) | (1 << 5) | (1 << 15) | (0b1_1111 << 18);
        surface.restore_modes(want);
        assert_eq!(
            surface.full_mode() & want,
            want,
            "mouse, SGR, alternate-scroll and kitty modes came back"
        );
    }

    #[test]
    fn an_old_keeper_stream_reads_by_key() {
        let (mut writer, reader) = UnixStream::pair().expect("socketpair");
        writer
            .write_all(
                b"shell=42\nprofile=\ntitle=kept\nsubtitle=\nmode=8\nactive=1\nindex=3\nwindow=0\n",
            )
            .expect("write the old stream");
        // An old keeper waits for the ack instead of ending the section, so
        // the writer stays open: only the quiet timeout ends the read.
        let started = std::time::Instant::now();
        let fields = Fields::read(&mut BufReader::new(reader));
        assert!(
            started.elapsed() >= FIELD_TIMEOUT,
            "the read ended on the quiet stream, not EOF"
        );
        assert_eq!(fields.shell(), Some(42));
        assert_eq!(fields.title(), "kept");
        assert_eq!(fields.index(), 3);
        assert!(fields.active());
        assert_eq!(fields.leaf(), 0, "an old keeper has no leaf");
        assert_eq!(fields.tree(), "", "and no tree");
        assert_eq!(fields.offset(), 0, "and no offset");
        drop(writer);
    }

    #[test]
    fn a_missing_keeper_key_does_not_shift_the_rest() {
        let (mut writer, reader) = UnixStream::pair().expect("socketpair");
        writer
            .write_all(b"shell=1\ntitle=t\nindex=4\n")
            .expect("write the stream");
        drop(writer);
        let fields = Fields::read(&mut BufReader::new(reader));
        assert_eq!(fields.shell(), Some(1));
        assert_eq!(fields.title(), "t");
        assert_eq!(fields.index(), 4, "index keeps its own value");
    }

    #[test]
    fn an_unknown_keeper_key_is_ignored() {
        let (mut writer, reader) = UnixStream::pair().expect("socketpair");
        writer
            .write_all(b"shell=7\nfuture=1\nleaf=2\ntree=H(2)\n\n")
            .expect("write the stream");
        drop(writer);
        let fields = Fields::read(&mut BufReader::new(reader));
        assert_eq!(fields.shell(), Some(7));
        assert_eq!(fields.leaf(), 2);
        assert_eq!(fields.tree(), "H(2)");
    }

    #[test]
    fn the_keeper_hands_the_master_back_for_adoption() {
        let dir = std::env::temp_dir().join(format!("rune-term-keepers-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let _drain = Drain::dir(dir.clone());
        let shared = delegate::Shared::new();
        let engine = term_vt::Engine::new(shared.delegate());
        let desc = term_vt::SurfaceDesc {
            shell: Some("/bin/sh".to_owned()),
            args: vec![
                "-c".to_owned(),
                r#"read line; printf 'got:%s' "$line""#.to_owned(),
            ],
            ..term_vt::SurfaceDesc::default()
        };
        let surface = std::sync::Arc::new(engine.create_surface(&desc).expect("create surface"));
        let mut link = crate::link::PtyLink::spawn(
            std::sync::Arc::clone(&surface),
            &desc,
            std::sync::Arc::clone(&shared),
        )
        .expect("spawn the shell");
        for line in 0..30 {
            surface.inject_output(format!("line-{line:02}\r\n").as_bytes());
        }
        surface.scroll(10);
        let (grid, offset) = link.snapshot();
        let dims = link.grid_dims();
        link.stop_reader();
        let (master, shell) = link.hand_over().expect("hand the master over");
        hand_over_fd(
            master,
            shell,
            None,
            "OC | Salvage\ncodebase".to_owned(),
            "working · opencode".to_owned(),
            1 << 3 | 1 << 5,
            true,
            0,
            0,
            1,
            "1",
            grid.as_bytes(),
            offset,
            dims,
            &dir,
        );
        let Some(mut adopted) = within(5, || adopt_all(&dir).pop()) else {
            panic!("the keeper never answered");
        };

        assert_eq!(adopted.shell, shell);
        assert_eq!(adopted.title, "OC | Salvage\ncodebase");
        assert_eq!(
            adopted
                .status
                .as_ref()
                .map(|status| status.subtitle.as_str()),
            Some("working · opencode")
        );
        assert_eq!(adopted.mode, 1 << 3 | 1 << 5);
        assert!(adopted.active);
        assert_eq!(adopted.index, 0);
        assert_eq!(adopted.offset, offset);
        assert!(
            String::from_utf8_lossy(&adopted.scrollback).contains("line-00"),
            "the keeper carried the old grid"
        );
        let restored = engine
            .create_surface(&term_vt::SurfaceDesc {
                cols: desc.cols,
                rows: desc.rows,
                ..term_vt::SurfaceDesc::default()
            })
            .expect("restore surface");
        restored.inject_output(&adopted.scrollback);
        restored.scroll(adopted.offset as i32);
        assert!(
            restored.display_offset().abs_diff(offset) <= 1,
            "the viewport came back"
        );
        let mut render = term_vt::RenderState::new(&restored);
        render.update();
        assert!(
            (0..render.lines()).any(|line| render.text_row(line).contains("line-00")),
            "the first scrollback line is reachable after replay"
        );
        // The surface has the master's state now, so the keeper may go; one
        // that never hears the ack keeps reading and races the link below.
        if let Some(mut ack) = adopted.ack.take() {
            let _ = ack.write_all(&[1]);
        }
        let link = crate::link::PtyLink::adopted(
            std::sync::Arc::clone(&surface),
            std::sync::Arc::clone(&shared),
            adopted.fd,
            adopted.shell,
            adopted.winsize,
        )
        .expect("the adopted link");
        link.write(b"hi\r");
        surface.scroll_to_bottom();
        let mut render = term_vt::RenderState::new(&surface);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            render.update();
            if (0..render.lines()).any(|line| render.text_row(line).contains("got:hi")) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the shell never answered"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The dump's dimensions travel with it: a pty whose winsize disagrees
    /// with the grid at handover must not move the replay off the dump's
    /// width, or wrapped rows replay at the wrong columns.
    #[test]
    fn adopt_replays_at_the_dump_dimensions_not_the_ptys() {
        let dir =
            std::env::temp_dir().join(format!("rune-term-keepers-{}-dims", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let _drain = Drain::dir(dir.clone());
        let shared = delegate::Shared::new();
        let engine = term_vt::Engine::new(shared.delegate());
        let desc = term_vt::SurfaceDesc {
            cols: 100,
            rows: 30,
            shell: Some("/bin/sh".to_owned()),
            args: vec!["-c".to_owned(), "sleep 30".to_owned()],
            ..term_vt::SurfaceDesc::default()
        };
        let surface = std::sync::Arc::new(engine.create_surface(&desc).expect("create surface"));
        let mut link = crate::link::PtyLink::spawn(
            std::sync::Arc::clone(&surface),
            &desc,
            std::sync::Arc::clone(&shared),
        )
        .expect("spawn the shell");
        // Lines longer than the width, so the grid wraps them.
        let wide: String = (0..40)
            .map(|n| format!("row-{n:02}-{}\r\n", "x".repeat(150)))
            .collect();
        surface.inject_output(wide.as_bytes());
        let shown = |surface: &term_vt::Surface| {
            let mut render = term_vt::RenderState::new(surface);
            render.update();
            let rows: Vec<String> = (0..render.lines())
                .map(|line| render.text_row(line))
                .collect();
            (rows, render.cursor())
        };
        let was = shown(&surface);
        let (grid, offset) = link.snapshot();
        let dims = link.grid_dims();
        assert_eq!(dims, (100, 30));
        link.stop_reader();
        let (master, shell) = link.hand_over().expect("hand the master over");
        // The pty disagrees with the grid: the shape that used to garble.
        crate::link::set_winsize(master.as_raw_fd(), (60, 30, 0, 0));
        hand_over_fd(
            master,
            shell,
            None,
            String::new(),
            String::new(),
            0,
            false,
            0,
            0,
            0,
            "",
            grid.as_bytes(),
            offset,
            dims,
            &dir,
        );
        let Some(mut adopted) = within(5, || adopt_all(&dir).pop()) else {
            panic!("the keeper never answered");
        };
        assert_eq!(adopted.grid, (100, 30), "the dump's dimensions came back");
        assert_eq!(adopted.winsize.0, 60, "the pty kept its own winsize");
        // Replay at the dump's dimensions, as open_adopted now does.
        let restored = engine
            .create_surface(&term_vt::SurfaceDesc {
                cols: adopted.grid.0,
                rows: adopted.grid.1,
                ..term_vt::SurfaceDesc::default()
            })
            .expect("restore surface");
        restored.inject_output(&adopted.scrollback);
        restored.scroll(adopted.offset as i32);
        assert_eq!(
            shown(&restored),
            was,
            "the replay matches at the dump width"
        );
        if let Some(mut ack) = adopted.ack.take() {
            let _ = ack.write_all(&[1]);
        }
    }

    /// Each kept shell remembers the window it came from, so a restart
    /// brings two windows back as two, not as one strip.
    #[test]
    fn kept_tabs_come_back_to_the_primary_window_until_a_second_can_open() {
        let root = std::env::temp_dir().join(format!("rune-term-windows-{}", std::process::id()));
        let dir = root.join("rune-term").join("keepers");
        let _drain = Drain::isolated(root.clone(), dir.clone());
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&dir).expect("the keepers dir");
        let shared = delegate::Shared::new();
        let engine = term_vt::Engine::new(shared.delegate());
        let desc = term_vt::SurfaceDesc {
            shell: Some("/bin/sh".to_owned()),
            ..term_vt::SurfaceDesc::default()
        };
        for window in [0usize, 1] {
            let surface =
                std::sync::Arc::new(engine.create_surface(&desc).expect("create surface"));
            let mut link = crate::link::PtyLink::spawn(
                std::sync::Arc::clone(&surface),
                &desc,
                std::sync::Arc::clone(&shared),
            )
            .expect("spawn the shell");
            let (grid, offset) = link.snapshot();
            let dims = link.grid_dims();
            link.stop_reader();
            let (master, shell) = link.hand_over().expect("hand the master over");
            hand_over_fd(
                master,
                shell,
                None,
                String::new(),
                String::new(),
                0,
                false,
                0,
                window,
                1,
                "1",
                grid.as_bytes(),
                offset,
                dims,
                &dir,
            );
        }
        let sockets = within(5, || {
            let count = fs::read_dir(&dir)
                .map(|entries| entries.count())
                .unwrap_or(0);
            (count >= 2).then_some(count)
        });
        assert_eq!(sockets, Some(2), "both keepers are listening");
        let mut model = crate::model::init();
        adopt(&mut model);
        // The keeper recorded window 1, but no second OS window can paint at
        // the pinned Rune, so both kept tabs land in the primary window.
        assert_eq!(model.window_ids(), vec![0], "one window is open");
        assert_eq!(model.window(0).unwrap().tabs.len(), 2);
    }

    #[test]
    fn an_alt_screen_pane_restores_its_screen_and_modes() {
        let root = std::env::temp_dir().join(format!("rune-term-alt-{}", std::process::id()));
        let dir = root.join("rune-term").join("keepers");
        let _drain = Drain::isolated(root.clone(), dir.clone());
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&dir).expect("the keepers dir");
        let shared = delegate::Shared::new();
        let engine = term_vt::Engine::new(shared.delegate());
        let desc = term_vt::SurfaceDesc {
            shell: Some("/bin/sh".to_owned()),
            args: vec![
                "-c".to_owned(),
                "printf '\\033[?1049h\\033[?1006h'; printf 'ALT-UI\\r\\n'; cat".to_owned(),
            ],
            ..term_vt::SurfaceDesc::default()
        };
        let surface = std::sync::Arc::new(engine.create_surface(&desc).expect("create surface"));
        let mut link = crate::link::PtyLink::spawn(
            std::sync::Arc::clone(&surface),
            &desc,
            std::sync::Arc::clone(&shared),
        )
        .expect("spawn the shell");
        let want = 1 << 12 | 1 << 5;
        within(5, || (surface.full_mode() & want == want).then_some(()));
        let mode = surface.full_mode();
        let (grid, offset) = link.snapshot();
        let dims = link.grid_dims();
        link.stop_reader();
        let (master, shell) = link.hand_over().expect("hand the master over");
        hand_over_fd(
            master,
            shell,
            None,
            String::new(),
            String::new(),
            mode,
            true,
            0,
            0,
            1,
            "1",
            grid.as_bytes(),
            offset,
            dims,
            &dir,
        );
        within(5, || {
            fs::read_dir(&dir)
                .map(|entries| entries.count() >= 1)
                .unwrap_or(false)
                .then_some(())
        });
        let mut model = crate::model::init();
        adopt(&mut model);
        // The adopted surface: the tab's pane.
        let restored =
            crate::tabs::surface_of(&model.window(0).unwrap().tabs[0]).expect("the adopted pane");
        let surface = &model.terminal.get(restored).expect("the host").surface;
        assert_eq!(
            surface.full_mode() & (1 << 12 | 1 << 5),
            1 << 12 | 1 << 5,
            "alt screen and mouse modes came back"
        );
        let mut render = term_vt::RenderState::new(surface);
        render.update();
        assert!(
            (0..render.lines()).any(|line| render.text_row(line).contains("ALT-UI")),
            "the alt screen's content is on the visible screen"
        );
        // A full-screen program's history is not replayed: its pane has
        // nothing to scroll behind the program's screen.
        assert_eq!(
            surface.display_offset(),
            0,
            "the restored pane opens on the live screen"
        );
    }

    #[test]
    fn a_keeper_that_is_not_listening_yet_is_waited_for() {
        let dir = std::env::temp_dir().join(format!("rune-term-late-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("the dir");
        let sock = dir.join("late.sock");
        let bound = sock.clone();
        let keeper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            let listener = std::os::unix::net::UnixListener::bind(&bound).expect("bind");
            std::thread::sleep(Duration::from_millis(200));
            drop(listener);
        });
        assert!(
            connect_when_listening(&sock).is_some(),
            "connected once the keeper listened"
        );
        keeper.join().ok();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_shape_round_trips_through_its_encoding() {
        let tree = Node::Split {
            axis: Axis::Horizontal,
            left: Box::new(Node::Leaf(Leaf {
                id: LeafId(1),
                surface: 0,
                mark: 0,
                cols: 40,
                rows: 24,
            })),
            right: Box::new(Node::Split {
                axis: Axis::Vertical,
                left: Box::new(Node::Leaf(Leaf {
                    id: LeafId(2),
                    surface: 0,
                    mark: 0,
                    cols: 40,
                    rows: 12,
                })),
                right: Box::new(Node::Leaf(Leaf {
                    id: LeafId(3),
                    surface: 0,
                    mark: 0,
                    cols: 40,
                    rows: 11,
                })),
            }),
        };
        let text = encode_shape(&tree);
        assert_eq!(text, "H(1,V(2,3))");
        let shape = decode_shape(&text).expect("the encoding parses");
        assert_eq!(shape.leaves(), 3);
        // A leaf whose keeper died prunes its side away.
        let kept: std::collections::BTreeSet<u32> = [1, 3].into_iter().collect();
        let pruned = shape.pruned(&kept).expect("two survive");
        assert_eq!(
            pruned,
            Shape::Split(
                Axis::Horizontal,
                Box::new(Shape::Leaf(1)),
                Box::new(Shape::Leaf(3)),
            )
        );
        assert!(decode_shape("H(1,").is_none(), "truncated");
        assert!(decode_shape("H(1,x)").is_none(), "not a leaf id");
    }

    #[test]
    fn a_split_tab_comes_back_as_one_tab_with_two_leaves() {
        let root = std::env::temp_dir().join(format!("rune-term-adopt-{}", std::process::id()));
        let dir = root.join("rune-term").join("keepers");
        let _drain = Drain::isolated(root.clone(), dir.clone());
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&dir).expect("the keepers dir");
        let shared = delegate::Shared::new();
        let engine = term_vt::Engine::new(shared.delegate());
        let desc = term_vt::SurfaceDesc {
            shell: Some("/bin/sh".to_owned()),
            ..term_vt::SurfaceDesc::default()
        };
        for (leaf, active) in [(1u32, false), (2, true)] {
            let surface =
                std::sync::Arc::new(engine.create_surface(&desc).expect("create surface"));
            let mut link = crate::link::PtyLink::spawn(
                std::sync::Arc::clone(&surface),
                &desc,
                std::sync::Arc::clone(&shared),
            )
            .expect("spawn the shell");
            let (grid, offset) = link.snapshot();
            let dims = link.grid_dims();
            link.stop_reader();
            let (master, shell) = link.hand_over().expect("hand the master over");
            hand_over_fd(
                master,
                shell,
                None,
                String::new(),
                String::new(),
                0,
                active,
                0,
                0,
                leaf,
                "H(1,2)",
                grid.as_bytes(),
                offset,
                dims,
                &dir,
            );
        }
        // The sockets exist once the keepers listen; adoption is one shot.
        let sockets = within(5, || {
            let count = fs::read_dir(&dir)
                .map(|entries| entries.count())
                .unwrap_or(0);
            (count >= 2).then_some(count)
        });
        assert_eq!(
            sockets,
            Some(2),
            "both keepers are listening before adopting"
        );
        let mut model = crate::model::init();
        adopt(&mut model);
        assert_eq!(model.window(0).unwrap().tabs.len(), 1, "one tab, not two");
        let tab = model.tab(0, 0).expect("the adopted tab");
        assert_eq!(
            crate::tabs::surfaces_of(&tab.root).len(),
            2,
            "the split came back in one tab"
        );
        // The pane the old instance focused is the tab's focused leaf: the
        // active pane was saved leaf 2, walked second of the rebuilt tree.
        assert_eq!(tab.focused, LeafId(3));
        assert_eq!(tab.mru, crate::tabs::surface_of(&tab));
    }
}
