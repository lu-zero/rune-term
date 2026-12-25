//! The delegate runs on the PTY reader thread and on the UI thread from `inject_output`.
//! It enqueues chrome and wakes. It does not write `Model`.

#[cfg(feature = "pty")]
use base64::Engine as _;
use std::collections::{HashMap, HashSet};
#[cfg(feature = "pty")]
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use rune::{Tx, Waker};
use term_vt::{
    Action, ClipboardType, ProgramStatusEvent, RenderState, SurfaceDelegate, SurfaceDesc, SurfaceId,
};

use crate::chrome::PANE_MARK;
use crate::model::Model;
use crate::split;
use crate::surfaces::{HostSurface, Progress};

static QUEUED_INJECT: Mutex<Option<Vec<u8>>> = Mutex::new(None);
static PUBLISHED: Mutex<Option<Arc<Shared>>> = Mutex::new(None);

/// Headless hooks and captured output for tests.
pub struct Harness {
    /// Pending wakeups not yet delivered.
    pub rearms: usize,
    /// True when a surface flag is still set, or a wakeup arrived before its flag existed.
    pub frame_flag: bool,
    /// Length of the captured output.
    pub output_len: usize,
}

/// Bytes the headless test injects as child output. `inject_output` does not
/// wake, so `poll` raises that surface's flag itself.
pub fn queue_inject(bytes: &[u8]) {
    *QUEUED_INJECT.lock().expect("inject") = Some(bytes.to_vec());
}

pub(crate) fn take_inject() -> Option<Vec<u8>> {
    QUEUED_INJECT.lock().expect("inject").take()
}

/// `RUNE_TERM_INJECT` is child output for a run with no shell.
pub(crate) fn read_inject_file() -> Option<Vec<u8>> {
    let path = std::env::var_os("RUNE_TERM_INJECT")?;
    match std::fs::read(&path) {
        Ok(bytes) => Some(bytes),
        Err(err) => {
            eprintln!(
                "rune-term: {}: {err}",
                std::path::Path::new(&path).display()
            );
            None
        }
    }
}

pub(crate) fn publish(shared: &Arc<Shared>) {
    *PUBLISHED.lock().expect("harness") = Some(Arc::clone(shared));
}

/// Every window's last size, for the exit hook, which has no model.
pub(crate) fn published_window_sizes() -> crate::geometry::Sizes {
    PUBLISHED
        .lock()
        .expect("harness")
        .as_ref()
        .map(|shared| shared.window_sizes())
        .unwrap_or_default()
}

/// The delegate's headless harness, when installed.
pub fn harness() -> Option<Harness> {
    PUBLISHED
        .lock()
        .expect("harness")
        .as_ref()
        .map(|shared| shared.report())
}

struct Flags {
    live: HashMap<SurfaceId, Arc<AtomicBool>>,
    /// Wakeups that arrived before `setup` published the flag.
    pending: HashSet<SurfaceId>,
}

/// A multiplexer pane's input, and the pane it is for.
type MuxInput = (mpsc::Sender<Vec<u8>>, u32);

pub struct Shared {
    events: Mutex<Vec<HostEvent>>,
    /// How often the handover bookkeeping ran; tests assert a no-op poll
    /// does not run it.
    #[cfg(feature = "pty")]
    handover_refreshes: AtomicUsize,
    /// Bumped by every output burst, so a hand-over can tell when a shell has
    /// gone quiet.
    output_serial: AtomicUsize,
    waker: Mutex<Option<Waker>>,
    flags: Mutex<Flags>,
    output: Mutex<Vec<u8>>,
    /// The shell the last output came from.
    output_surface: Mutex<Option<SurfaceId>>,
    #[cfg(feature = "pty")]
    links: Mutex<HashMap<SurfaceId, crate::link::PtyLink>>,
    #[cfg(feature = "pty")]
    profiles: Mutex<HashMap<SurfaceId, String>>,
    /// Tab title and the status it last showed, as JSON, at handover, so a
    /// kept shell comes back labelled with its state and colour too.
    #[cfg(feature = "pty")]
    tab_text: Mutex<HashMap<SurfaceId, (String, String)>>,
    /// Terminal mode bits at handover, so a program's mouse/scroll control survives.
    #[cfg(feature = "pty")]
    pane_modes: Mutex<HashMap<SurfaceId, u32>>,
    mux_input: Mutex<HashMap<SurfaceId, MuxInput>>,
    #[cfg(feature = "pty")]
    active_surface: Mutex<Option<SurfaceId>>,
    #[cfg(feature = "pty")]
    tab_index: Mutex<HashMap<SurfaceId, usize>>,
    /// The window each surface's tab was in at handover, so a restart
    /// brings the tabs back to the windows they came from.
    #[cfg(feature = "pty")]
    tab_window: Mutex<HashMap<SurfaceId, usize>>,
    /// Where a surface sits in its tab's split tree at handover: the leaf's
    /// id and the tab's shape, so a restart can rebuild the split.
    #[cfg(feature = "pty")]
    tab_shape: Mutex<HashMap<SurfaceId, (u32, String)>>,
    #[cfg(feature = "pty")]
    sessions: Mutex<Vec<crate::session_state::SavedSession>>,
    window_size: Mutex<std::collections::BTreeMap<usize, crate::geometry::Size>>,
    control: Mutex<
        Vec<(
            term_control::Request,
            mpsc::SyncSender<term_control::Response>,
        )>,
    >,
    rearms: AtomicUsize,
    #[cfg(feature = "pty")]
    scroll_to_bottom: AtomicBool,
}

pub(crate) enum HostEvent {
    /// Quit requested over IPC, so exit hooks such as handover still run.
    Quit,
    Action {
        id: SurfaceId,
        action: Action,
    },
    Close(SurfaceId),
    Clipboard {
        kind: ClipboardType,
        text: String,
    },
    /// A program's kitty clipboard read (OSC 5522), after a paste event.
    ClipboardRead {
        surface: SurfaceId,
        read: term_vt::ClipboardRead,
    },
    /// A click on a system notification, for the surface that posted it.
    Notification { surface: Option<SurfaceId> },
    Mux {
        group: crate::chrome::TabGroupId,
        update: term_mux::tmux::Update,
    },
    /// The link to a group's multiplexer ended without its `%exit`.
    MuxLost {
        group: crate::chrome::TabGroupId,
        reason: String,
    },
    /// The programs a session's close would end, as the multiplexer named them,
    /// for the window that asked.
    Running {
        window: crate::model::WindowId,
        close: crate::closing::Close,
        running: Vec<String>,
    },
    #[cfg(feature = "pty")]
    /// A program asked the terminal to open a URL through iTerm2's OpenURL.
    OpenUrl {
        /// The URL to open.
        url: String,
    },
}

#[cfg(feature = "pty")]
/// iTerm2's request to open a URL, carrying base64 in `OpenURL=:`.
pub(crate) fn open_url_request(bytes: &[u8]) -> Option<(usize, String)> {
    const PREFIX: &[u8] = b"\x1b]1337;OpenURL=:";
    let at = bytes
        .windows(PREFIX.len())
        .position(|part| part == PREFIX)?;
    let after = &bytes[at + PREFIX.len()..];
    let end = after
        .iter()
        .position(|&byte| byte == b'\x07')
        .or_else(|| after.windows(2).position(|part| part == b"\x1b\\"))?;
    let payload = std::str::from_utf8(&after[..end]).ok()?;
    let url = base64::engine::general_purpose::STANDARD
        .decode(payload.as_bytes())
        .ok()?;
    Some((at + PREFIX.len() + end, String::from_utf8(url).ok()?))
}

struct Delegate {
    shared: Arc<Shared>,
}

impl Shared {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            events: Mutex::new(Vec::new()),
            waker: Mutex::new(None),
            flags: Mutex::new(Flags {
                live: HashMap::new(),
                pending: HashSet::new(),
            }),
            output: Mutex::new(Vec::new()),
            output_surface: Mutex::new(None),
            #[cfg(feature = "pty")]
            links: Mutex::new(HashMap::new()),
            #[cfg(feature = "pty")]
            profiles: Mutex::new(HashMap::new()),
            #[cfg(feature = "pty")]
            tab_text: Mutex::new(HashMap::new()),
            #[cfg(feature = "pty")]
            pane_modes: Mutex::new(HashMap::new()),
            mux_input: Mutex::new(HashMap::new()),
            #[cfg(feature = "pty")]
            active_surface: Mutex::new(None),
            #[cfg(feature = "pty")]
            tab_index: Mutex::new(HashMap::new()),
            #[cfg(feature = "pty")]
            tab_window: Mutex::new(HashMap::new()),
            #[cfg(feature = "pty")]
            tab_shape: Mutex::new(HashMap::new()),
            #[cfg(feature = "pty")]
            sessions: Mutex::new(Vec::new()),
            window_size: Mutex::new(std::collections::BTreeMap::new()),
            control: Mutex::new(Vec::new()),
            rearms: AtomicUsize::new(0),
            #[cfg(feature = "pty")]
            scroll_to_bottom: AtomicBool::new(false),
            #[cfg(feature = "pty")]
            handover_refreshes: AtomicUsize::new(0),
            output_serial: AtomicUsize::new(0),
        })
    }

    pub(crate) fn delegate(self: &Arc<Self>) -> Arc<dyn SurfaceDelegate> {
        Arc::new(Delegate {
            shared: Arc::clone(self),
        })
    }

    #[cfg(all(test, not(feature = "pty")))]
    pub(crate) fn take_output(&self) -> Vec<u8> {
        std::mem::take(&mut *self.output.lock().expect("output"))
    }

    #[cfg(all(test, not(feature = "pty")))]
    pub(crate) fn take_output_surface(&self) -> Option<SurfaceId> {
        self.output_surface.lock().expect("output").take()
    }

    pub(crate) fn set_waker(&self, waker: Waker) {
        *self.waker.lock().expect("waker") = Some(waker);
    }

    pub(crate) fn insert_flag(&self, id: SurfaceId, flag: Arc<AtomicBool>) {
        let mut flags = self.flags.lock().expect("flags");
        if flags.pending.remove(&id) {
            flag.store(true, Ordering::Release);
        }
        flags.live.insert(id, flag);
    }

    /// Drop the shell's flag and its link. Dropping the link hangs up the shell.
    pub(crate) fn forget(&self, id: SurfaceId) {
        let mut flags = self.flags.lock().expect("flags");
        flags.live.remove(&id);
        flags.pending.remove(&id);
        drop(flags);
        self.mux_input.lock().expect("mux input").remove(&id);
        #[cfg(feature = "pty")]
        {
            self.profiles.lock().expect("profiles").remove(&id);
            // Not dropped under the lock: the reader may be writing a reply.
            let link = self.links.lock().expect("links").remove(&id);
            drop(link);
        }
    }

    #[cfg(feature = "pty")]
    /// The pane's foreground process cwd, when its link is a local pty.
    #[cfg(feature = "pty")]
    pub(crate) fn cwd_of(&self, id: SurfaceId) -> Option<String> {
        self.links
            .lock()
            .expect("links")
            .get(&id)
            .and_then(|link| link.cwd())
    }

    #[cfg(feature = "pty")]
    pub(crate) fn insert_link(&self, id: SurfaceId, link: crate::link::PtyLink) {
        self.links.lock().expect("links").insert(id, link);
    }

    /// Ask the program in front of `id`'s pane to repaint: the winsize nudge
    /// a hand-over restore uses, so a wiped pane redraws at once.
    #[cfg(feature = "pty")]
    pub(crate) fn refresh_link(&self, id: SurfaceId) -> bool {
        if let Some(link) = self.links.lock().expect("links").get(&id) {
            link.refresh();
            true
        } else {
            false
        }
    }

    #[cfg(feature = "pty")]
    fn note_profile(&self, id: SurfaceId, profile: String) {
        self.profiles.lock().expect("profiles").insert(id, profile);
    }

    #[cfg(feature = "pty")]
    fn profile_of(&self, id: SurfaceId) -> Option<String> {
        self.profiles.lock().expect("profiles").get(&id).cloned()
    }

    /// Remember what the tab currently shows for this shell, for handover.
    #[cfg(feature = "pty")]
    fn note_tab_text(&self, id: SurfaceId, model: &Model) {
        let text = crate::tabs::tab_of_surface(model, id).and_then(|index| {
            let tab = model.tab(0, index)?;
            let status = tab
                .status
                .as_ref()
                .and_then(|status| serde_json::to_string(status).ok())
                .unwrap_or_default();
            Some((tab.title.clone(), status))
        });
        // A tab that cleared its text writes the empty one over the old, so a
        // restart does not bring back what was dropped.
        let mut held = self.tab_text.lock().expect("tab text");
        match text {
            Some(text) => held.insert(id, text),
            None => held.remove(&id),
        };
    }

    #[cfg(feature = "pty")]
    pub(crate) fn set_scroll_to_bottom(&self, on: bool) {
        self.scroll_to_bottom.store(on, Ordering::Relaxed);
    }

    #[cfg(feature = "pty")]
    pub(crate) fn scroll_to_bottom(&self) -> bool {
        self.scroll_to_bottom.load(Ordering::Relaxed)
    }

    /// Moves on every output burst, for the hand-over's quiet check.
    #[cfg(feature = "pty")]
    pub(crate) fn output_serial(&self) -> usize {
        self.output_serial.load(Ordering::Relaxed)
    }

    /// The surface whose tab is active, so its keeper can restore the selection.
    #[cfg(feature = "pty")]
    pub(crate) fn note_active_surface(&self, surface: Option<SurfaceId>) {
        *self.active_surface.lock().expect("active surface") = surface;
    }

    #[cfg(feature = "pty")]
    pub(crate) fn active_surface(&self) -> Option<SurfaceId> {
        *self.active_surface.lock().expect("active surface")
    }

    #[cfg(feature = "pty")]
    pub(crate) fn note_sessions(&self, sessions: Vec<crate::session_state::SavedSession>) {
        *self.sessions.lock().expect("saved sessions") = sessions;
    }

    #[cfg(feature = "pty")]
    pub(crate) fn sessions(&self) -> Vec<crate::session_state::SavedSession> {
        self.sessions.lock().expect("saved sessions").clone()
    }

    #[cfg(feature = "pty")]
    pub(crate) fn note_tab_index(&self, surface: SurfaceId, index: usize) {
        self.tab_index
            .lock()
            .expect("tab index")
            .insert(surface, index);
    }

    #[cfg(feature = "pty")]
    pub(crate) fn note_tab_window(&self, surface: SurfaceId, window: usize) {
        self.tab_window
            .lock()
            .expect("tab window")
            .insert(surface, window);
    }

    #[cfg(feature = "pty")]
    pub(crate) fn tab_window(&self, surface: SurfaceId) -> usize {
        self.tab_window
            .lock()
            .expect("tab window")
            .get(&surface)
            .copied()
            .unwrap_or(0)
    }

    #[cfg(feature = "pty")]
    pub(crate) fn tab_index(&self, surface: SurfaceId) -> usize {
        self.tab_index
            .lock()
            .expect("tab index")
            .get(&surface)
            .copied()
            .unwrap_or(usize::MAX)
    }

    #[cfg(feature = "pty")]
    pub(crate) fn note_tab_shape(&self, surface: SurfaceId, leaf: u32, tree: String) {
        self.tab_shape
            .lock()
            .expect("tab shape")
            .insert(surface, (leaf, tree));
    }

    /// The surface's leaf id and tab shape at the last frame.
    #[cfg(feature = "pty")]
    pub(crate) fn tab_shape(&self, surface: SurfaceId) -> Option<(u32, String)> {
        self.tab_shape
            .lock()
            .expect("tab shape")
            .get(&surface)
            .cloned()
    }

    pub(crate) fn is_mux(&self, surface: SurfaceId) -> bool {
        self.mux_input
            .lock()
            .expect("mux input")
            .contains_key(&surface)
    }

    /// Keep one window's size, written once at exit so a restart opens each
    /// window at the same geometry.
    pub(crate) fn note_window_size(&self, window: usize, size: [f32; 2]) {
        self.window_size
            .lock()
            .expect("window size")
            .insert(window, (size[0], size[1]));
    }

    /// Every window's last size, for the exit hook.
    pub(crate) fn window_sizes(&self) -> crate::geometry::Sizes {
        self.window_size.lock().expect("window size").clone()
    }

    /// Remember the terminal modes so the adopted surface can re-enable them.
    #[cfg(feature = "pty")]
    fn note_mode(&self, id: SurfaceId, mode: u32) {
        self.pane_modes.lock().expect("pane modes").insert(id, mode);
    }

    #[cfg(feature = "pty")]
    fn mode_of(&self, id: SurfaceId) -> u32 {
        self.pane_modes
            .lock()
            .expect("pane modes")
            .get(&id)
            .copied()
            .unwrap_or_default()
    }

    #[cfg(feature = "pty")]
    fn tab_text(&self, id: SurfaceId) -> (String, String) {
        self.tab_text
            .lock()
            .expect("tab text")
            .get(&id)
            .cloned()
            .unwrap_or_default()
    }

    #[cfg(all(unix, feature = "pty"))]
    pub(crate) fn is_adopted(&self, id: SurfaceId) -> bool {
        self.links
            .lock()
            .expect("links")
            .get(&id)
            .is_some_and(crate::link::PtyLink::is_adopted)
    }

    /// The winsize follows the grid: `cols * cell_px` by `rows * cell_px`.
    #[cfg(feature = "pty")]
    fn resize_links(&self, terminal: &mut rune_term_core::terminal::Terminal) {
        let mut links = self.links.lock().expect("links");
        for host in terminal.iter_mut() {
            if host.cols == 0 || host.rows == 0 || host.cell_px.0 == 0 {
                continue;
            }
            if let Some(link) = links.get_mut(&host.surface.id()) {
                link.resize((
                    host.cols,
                    host.rows,
                    host.cols.saturating_mul(host.cell_px.0),
                    host.rows.saturating_mul(host.cell_px.1),
                ));
            }
        }
    }

    #[cfg(feature = "pty")]
    pub(crate) fn closed(&self, id: SurfaceId) {
        self.push(HostEvent::Close(id));
    }

    pub(crate) fn route_to_mux(&self, id: SurfaceId, input: mpsc::Sender<Vec<u8>>, pane: u32) {
        self.mux_input
            .lock()
            .expect("mux input")
            .insert(id, (input, pane));
    }

    /// Send a named key to a mux pane, so the multiplexer encodes it for the
    /// pane's own terminal type. False when the surface is not a mux pane or
    /// the command could not be queued.
    pub(crate) fn send_mux_key(&self, id: SurfaceId, name: &str) -> bool {
        let input = self.mux_input.lock().expect("mux input");
        let Some((sender, pane)) = input.get(&id) else {
            return false;
        };
        sender
            .send(term_mux::tmux::send_key(*pane, name).into_bytes())
            .is_ok()
    }

    pub(crate) fn push_mux(
        &self,
        group: crate::chrome::TabGroupId,
        update: term_mux::tmux::Update,
    ) {
        self.push(HostEvent::Mux { group, update });
    }

    pub(crate) fn push_mux_lost(&self, group: crate::chrome::TabGroupId, reason: String) {
        self.push(HostEvent::MuxLost { group, reason });
    }

    pub(crate) fn push_running(
        &self,
        window: crate::model::WindowId,
        close: crate::closing::Close,
        running: Vec<String>,
    ) {
        self.push(HostEvent::Running {
            window,
            close,
            running,
        });
    }

    #[cfg(feature = "pty")]
    pub(crate) fn running(&self, id: SurfaceId) -> Option<String> {
        self.links.lock().expect("links").get(&id)?.running()
    }

    #[cfg(not(feature = "pty"))]
    pub(crate) fn running(&self, _id: SurfaceId) -> Option<String> {
        None
    }

    pub(crate) fn note_rearm(&self) {
        self.rearms.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn enqueue_control(
        &self,
        req: term_control::Request,
        tx: mpsc::SyncSender<term_control::Response>,
    ) {
        self.control.lock().expect("control").push((req, tx));
        self.wake();
    }

    fn take_control(
        &self,
    ) -> Vec<(
        term_control::Request,
        mpsc::SyncSender<term_control::Response>,
    )> {
        std::mem::take(&mut *self.control.lock().expect("control"))
    }

    fn take_events(&self) -> Vec<HostEvent> {
        std::mem::take(&mut *self.events.lock().expect("events"))
    }

    pub(crate) fn push(&self, event: HostEvent) {
        self.events.lock().expect("events").push(event);
        self.wake();
    }

    /// How many events wait for a window's turn, in tests.
    #[cfg(all(test, not(feature = "pty")))]
    pub(crate) fn events_len(&self) -> usize {
        self.events.lock().expect("events").len()
    }

    /// Put an event back at the front, for a window whose turn comes later.
    pub(crate) fn push_front(&self, event: HostEvent) {
        self.events.lock().expect("events").insert(0, event);
        self.wake();
    }

    fn wake(&self) {
        if let Some(waker) = self.waker.lock().expect("waker").as_ref() {
            waker();
        }
    }

    /// `wakeup` sets the flag and wakes only on the false→true edge.
    pub(crate) fn raise(&self, id: SurfaceId) {
        self.output_serial.fetch_add(1, Ordering::Relaxed);
        let mut flags = self.flags.lock().expect("flags");
        if let Some(flag) = flags.live.get(&id).cloned() {
            drop(flags);
            if !flag.swap(true, Ordering::AcqRel) {
                self.wake();
            }
            return;
        }
        if flags.pending.insert(id) {
            drop(flags);
            self.wake();
        }
    }

    /// Whether any surface has undrawn damage. Poll reports this as a state
    /// change, so a wake that carries only terminal output still gets a
    /// frame — Rune's resting-wake path skips the frame when poll says
    /// nothing changed.
    pub(crate) fn any_surface_dirty(&self) -> bool {
        let flags = self.flags.lock().expect("flags");
        !flags.pending.is_empty() || flags.live.values().any(|flag| flag.load(Ordering::Acquire))
    }

    fn report(&self) -> Harness {
        let flags = self.flags.lock().expect("flags");
        let frame_flag = !flags.pending.is_empty()
            || flags.live.values().any(|flag| flag.load(Ordering::Acquire));
        Harness {
            rearms: self.rearms.load(Ordering::Acquire),
            frame_flag,
            output_len: self.output.lock().expect("output").len(),
        }
    }
}

impl SurfaceDelegate for Delegate {
    fn wakeup(&self, surface: SurfaceId) {
        self.shared.raise(surface);
    }

    fn action(&self, surface: SurfaceId, action: Action) {
        self.shared.push(HostEvent::Action {
            id: surface,
            action,
        });
    }

    fn clipboard_write(&self, _surface: SurfaceId, kind: ClipboardType, text: String) {
        self.shared.push(HostEvent::Clipboard { kind, text });
    }

    fn clipboard_read(&self, surface: SurfaceId, read: term_vt::ClipboardRead) {
        self.shared
            .push(HostEvent::ClipboardRead { surface, read });
    }

    fn close_surface(&self, surface: SurfaceId) {
        self.shared.push(HostEvent::Close(surface));
    }

    /// The tab strip draws program status, so answer the OSC 7501 support query.
    fn handles_program_status(&self) -> bool {
        true
    }

    fn output(&self, surface: SurfaceId, bytes: &[u8]) {
        if let Some((input, pane)) = self
            .shared
            .mux_input
            .lock()
            .expect("mux input")
            .get(&surface)
        {
            let _ = input.send(term_mux::tmux::send_keys(*pane, bytes).into_bytes());
            return;
        }
        #[cfg(feature = "pty")]
        if let Some(link) = self.shared.links.lock().expect("links").get(&surface) {
            link.write(bytes);
            return;
        }
        *self.shared.output_surface.lock().expect("output") = Some(surface);
        self.shared
            .output
            .lock()
            .expect("output")
            .extend_from_slice(bytes);
    }
}

pub fn setup(model: &mut Model, waker: Waker) {
    model.shared.set_waker(waker);
    crate::mux::start_queued_profile(model);
    let profile = model
        .active_tab(0)
        .map(|t| t.profile.clone())
        .unwrap_or_else(|| model.config.default_profile_name().to_owned());
    #[cfg(all(unix, feature = "pty"))]
    if model
        .terminal
        .focus_primary()
        .is_some_and(|host| model.shared.is_adopted(host.surface.id()))
    {
        // The pane was adopted at startup: its shell is already there.
        crate::mux::attach_queued(model);
        return;
    }
    let id = open_host(model, PANE_MARK, 0, 0, Some(&profile), None);
    crate::chrome_view::attach_initial(model, 0, id);
    crate::mux::attach_queued(model);
}

/// Zero means "keep everything"; the grid grows its history as rows scroll.
fn scrollback_limit(lines: usize) -> usize {
    if lines == 0 {
        usize::MAX
    } else {
        lines
    }
}

pub(crate) fn surface_desc_for(
    resolved: &crate::settings::Resolved,
    cols: u16,
    rows: u16,
    scrollback: usize,
) -> SurfaceDesc {
    let mut desc = SurfaceDesc {
        scrollback: scrollback_limit(scrollback),
        ..SurfaceDesc::default()
    };
    if cols > 0 {
        desc.cols = cols;
    }
    if rows > 0 {
        desc.rows = rows;
    }
    if let Some(shell) = &resolved.shell {
        desc.shell = shell.program.clone();
        desc.args = shell.args.clone();
    }
    if let Some(cwd) = &resolved.cwd {
        desc.working_dir = Some(expand_tilde(cwd));
    }
    desc
}

/// The description a new local surface opens with: the profile's settings,
/// its directory, overridden by an inherited one.
pub(crate) fn open_desc(
    model: &Model,
    profile: &str,
    cols: u16,
    rows: u16,
    cwd: Option<&str>,
) -> SurfaceDesc {
    let resolved = model.config.resolve_profile(profile);
    let mut desc = surface_desc_for(
        &resolved,
        cols,
        rows,
        model.config.settings.scrollback_lines,
    );
    if let Some(cwd) = cwd {
        desc.working_dir = Some(expand_tilde(cwd));
    }
    desc
}

/// The OSC 7577 token a spawned pane offers: vibe scrubs it from the
/// program's own environment and tags its resume records with it. Only
/// ever needs to differ from every other pane's, so it hashes the
/// process id with a per-pane counter.
#[cfg(feature = "pty")]
fn resume_token() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)).hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

fn expand_tilde(path: &str) -> String {
    let rest = match path.strip_prefix('~') {
        Some("") => None,
        Some(rest) => match rest.strip_prefix('/') {
            Some(rest) => Some(rest),
            None => return path.to_owned(),
        },
        None => return path.to_owned(),
    };
    let Ok(home) = etcetera::home_dir() else {
        return path.to_owned();
    };
    rest.map_or(home.clone(), |rest| home.join(rest))
        .to_string_lossy()
        .into_owned()
}

/// One surface, one damage flag, one effect mark.
/// The colors the parser reports for color queries, from the profile's
/// palette, so a query burst is answered on the parse thread.
pub(crate) fn set_query_palette(model: &Model, surface: &term_vt::Surface, profile: &str) {
    let palette = model.config.resolve_palette_for(profile);
    surface.set_query_palette(palette.fg, palette.bg);
}

pub(crate) fn open_host(
    model: &mut Model,
    mark: u32,
    cols: u16,
    rows: u16,
    profile: Option<&str>,
    cwd: Option<&str>,
) -> SurfaceId {
    let profile = profile
        .map(str::to_owned)
        .unwrap_or_else(|| model.config.default_profile_name().to_owned());
    let desc = open_desc(model, &profile, cols, rows, cwd);
    let surface = open_bare(model, mark, cols, rows, &desc);
    let id = surface.id();
    set_query_palette(model, &surface, &profile);
    #[cfg(feature = "pty")]
    spawn_link(model, surface, id, &desc, &profile);
    id
}

/// A local tab whose pane runs `program` directly, with the profile's
/// settings and directory: a vibe session tab does this.
pub(crate) fn open_program(
    model: &mut Model,
    mark: u32,
    cols: u16,
    rows: u16,
    profile: &str,
    program: &str,
    args: &[String],
    cwd: Option<&str>,
) -> SurfaceId {
    let mut desc = open_desc(model, profile, cols, rows, cwd);
    desc.shell = Some(program.to_owned());
    desc.args = args.to_vec();
    let surface = open_bare(model, mark, cols, rows, &desc);
    let id = surface.id();
    set_query_palette(model, &surface, profile);
    #[cfg(feature = "pty")]
    spawn_link(model, surface, id, &desc, profile);
    id
}

#[cfg(feature = "pty")]
fn spawn_link(
    model: &mut Model,
    surface: Arc<term_vt::Surface>,
    id: SurfaceId,
    desc: &SurfaceDesc,
    profile: &str,
) {
    let mut extra = Vec::new();
    extra.push(("OSC7577_TOKEN".to_owned(), resume_token()));
    if model
        .config
        .profile(profile)
        .is_some_and(|profile| profile.browse)
    {
        extra.push((
            "BROWSER".to_owned(),
            crate::settings::BROWSER_HELPER.to_owned(),
        ));
    }
    let link =
        crate::link::PtyLink::spawn_with_env(surface, desc, Arc::clone(&model.shared), extra)
            .expect("spawn shell");
    model.shared.insert_link(id, link);
    model.shared.note_profile(id, profile.to_owned());
}

/// One surface that belongs to a keeper-held shell: no spawn; the link takes
/// the master over.
#[cfg(all(unix, feature = "pty"))]
pub(crate) fn open_adopted(
    model: &mut Model,
    mark: u32,
    ad: crate::handover::Adopted,
) -> SurfaceId {
    // The dump was written at its own dimensions, so the replay surface
    // is created at those, not at the pty's winsize: wrapped rows and the
    // newline-counted row positions then replay exactly, and the layout
    // reflows the grid to the window afterwards.
    let (cols, rows) = ad.grid;
    let desc = SurfaceDesc {
        cols,
        rows,
        scrollback: scrollback_limit(model.config.settings.scrollback_lines),
        ..SurfaceDesc::default()
    };
    let surface = open_bare(model, mark, cols, rows, &desc);
    let id = surface.id();
    // The link's cached winsize must match the pty, not the dump: `resize`
    // skips the write when the layout asks for the cached size.
    let link = crate::link::PtyLink::adopted(
        surface.clone(),
        Arc::clone(&model.shared),
        ad.fd,
        ad.shell,
        ad.winsize,
    )
    .expect("adopted link");
    model.shared.insert_link(id, link);
    if let Some(profile) = &ad.profile {
        set_query_palette(model, &surface, profile);
        model.shared.note_profile(id, profile.clone());
    }
    // Modes before the grid, except the alternate screen: the grid dump
    // carries both screens and switches itself, and a replayed ?1049h would
    // swap back and clear what was just written.
    surface.restore_modes_without_alt(ad.mode);
    surface.inject_output(&ad.scrollback);
    surface.inject_output(&ad.blob);
    surface.scroll(ad.offset as i32);
    if let Some(link) = model.shared.links.lock().expect("links").get(&id) {
        link.refresh();
    }
    // The replay carries no program status, so the pane's title and the tab's
    // status come back from what the keeper saved.
    let title = ad.title;
    let status = ad.status;
    if let Some(status) = status.filter(|status| *status != crate::chrome::TabStatus::default()) {
        model.pane_program.entry(id).or_default().status = Some(status);
    }
    if !title.is_empty() {
        if let Some(host) = model.terminal.get_mut(id) {
            host.title = title;
        }
    }
    // The surface has the master's state now, so the keeper may go; one that
    // never hears this keeps the shell and serves the next instance.
    if let Some(mut ack) = ad.ack {
        let _ = std::io::Write::write_all(&mut ack, &[1]);
    }
    id
}

/// Hand the local shells to their keepers: Rune ends without them, the
/// keepers hold the masters, and the next instance adopts them.
/// A click on a system notification, from whichever thread macOS delivers
/// it on: queued for the window that owns the surface, like any other event.
pub fn focus_from_notification(surface: Option<SurfaceId>) {
    let Some(shared) = PUBLISHED.lock().expect("harness").clone() else {
        return;
    };
    shared.push(HostEvent::Notification { surface });
}

/// Waits, bounded, until `syncing` is false and `serial` has not moved for a
/// quiet moment: a program mid synchronized frame would be captured torn.
#[cfg(any(feature = "pty", test))]
fn settle(
    mut syncing: impl FnMut() -> bool,
    mut serial: impl FnMut() -> usize,
    bound: std::time::Duration,
) {
    let deadline = std::time::Instant::now() + bound;
    loop {
        let before = serial();
        if !syncing() {
            std::thread::sleep(std::time::Duration::from_millis(10));
            if serial() == before {
                return;
            }
        }
        if std::time::Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[cfg(all(unix, feature = "pty"))]
pub(crate) fn handover_all() {
    let Some(shared) = PUBLISHED.lock().expect("harness").clone() else {
        return;
    };
    // Only a quit that refreshed the notes knows the sessions; an empty
    // default would wipe the file for the next launch.
    if shared.handover_refreshes.load(Ordering::Relaxed) > 0 {
        crate::session_state::save(&shared.sessions());
    }
    if !crate::handover::requested() {
        return;
    }
    let Some(dir) = crate::handover::keepers_dir() else {
        return;
    };
    let active = shared.active_surface();
    let mut links: Vec<(SurfaceId, crate::link::PtyLink)> =
        shared.links.lock().expect("links").drain().collect();
    // A program mid synchronized frame, or one still writing, would be
    // captured torn: wait for both to settle, bounded.
    settle(
        || links.iter().any(|(_, link)| link.synchronized_output()),
        || shared.output_serial(),
        std::time::Duration::from_millis(200),
    );
    // No byte may move behind a snapshot: every reader stops first, and the
    // keepers read from there.
    for (_, link) in links.iter_mut() {
        link.stop_reader();
    }
    for (id, mut link) in links {
        // The dump is width-sensitive (wrapped rows rely on the cursor
        // wrapping at the dump width), so its own dimensions travel with
        // it and the next instance replays at exactly those; the pty is
        // flushed to the grid's dimensions so output the keeper captures
        // meanwhile is formatted at the same width.
        link.flush_size();
        let dims = link.grid_dims();
        let (grid, offset) = link.snapshot();
        let Some((master, shell)) = link.hand_over() else {
            continue;
        };
        let (title, subtitle) = shared.tab_text(id);
        let (leaf, tree) = shared.tab_shape(id).unwrap_or_default();
        crate::handover::hand_over_fd(
            master,
            shell,
            shared.profile_of(id),
            title,
            subtitle,
            shared.mode_of(id),
            active == Some(id),
            shared.tab_index(id),
            shared.tab_window(id),
            leaf,
            &tree,
            grid.as_bytes(),
            offset,
            dims,
            &dir,
        );
    }
}

/// A surface with nothing on the far end yet. The caller connects it. A zero
/// size is unsized until the first layout.
pub(crate) fn open_bare(
    model: &mut Model,
    mark: u32,
    cols: u16,
    rows: u16,
    desc: &SurfaceDesc,
) -> Arc<term_vt::Surface> {
    let flag = Arc::new(AtomicBool::new(false));
    let surface = Arc::new(model.engine.create_surface(desc).expect("create surface"));
    let id = surface.id();
    model.shared.insert_flag(id, Arc::clone(&flag));
    let render = RenderState::new(&surface);
    model.terminal.insert(HostSurface {
        surface: Arc::clone(&surface),
        render,
        mark,
        title: "rune-term".to_string(),
        bell: false,
        progress: None,
        blink: true,
        frame_flag: flag,
        resized: AtomicBool::new(false),
        cols,
        rows,
        cell_px: (0, 0),
        wheel_remainder: 0.0,
        pointer: rune_term_core::surfaces::Pointer::Idle,
        scrollbar: crate::scrollback::ScrollbarState::default(),
        hover_link: None,
        hover_probe: None,
    });
    surface
}

pub fn poll(model: &mut Model, now: f64, tx: &mut Tx) -> bool {
    #[cfg(feature = "pty")]
    model
        .shared
        .set_scroll_to_bottom(model.config.settings.scroll_to_bottom_on_input);
    // Each window runs poll in its own turn, over the one event queue, so an
    // event is applied only in the turn of the window that owns it: the one
    // `route` names, or this turn's own window for an event that names none.
    let own = crate::model::window_id(tx.window_key()).unwrap_or(0);
    crate::menu::sync(model, own);
    let events = model.shared.take_events();
    let mut chrome = false;
    for event in events {
        match route(&event) {
            Some(route) if !model.routes(route) => {
                // Its window is closed: drop it rather than apply it to another.
                continue;
            }
            Some(route) => {
                if model.route_window(route) != Some(own) {
                    // Another window's: put it back for that window's turn.
                    model.shared.push_front(event);
                    continue;
                }
            }
            None => {}
        }
        if apply(model, event, tx) {
            chrome = true;
        }
    }
    for (req, resp_tx) in model.shared.take_control() {
        let _ = resp_tx.send(crate::ipc::handle_control_request(model, req));
    }
    if let Some(bytes) = model.pending_inject.take() {
        if let Some(host) = model.terminal.focus_primary_mut() {
            host.surface.inject_output(&bytes);
            host.frame_flag.store(true, Ordering::Release);
        }
    }
    let sized = model
        .terminal
        .primary(own as u64)
        .is_some_and(|host| host.cols > 0 && host.rows > 0);
    if sized {
        if let Some(bytes) = model.inject_when_sized.take() {
            if let Some(host) = model.terminal.focus_primary_mut() {
                host.surface.inject_output(&bytes);
                host.frame_flag.store(true, Ordering::Release);
            }
        }
    }
    #[cfg(feature = "pty")]
    model.shared.resize_links(&mut model.terminal);
    crate::mux::report_restored(model);
    crate::mux::report(model, own);
    if crate::tabs::sync_cwd_chrome(model) {
        chrome = true;
    }
    if crate::scrollback::refresh(model, now, tx) {
        chrome = true;
    }
    // Rune reports a new titlebar height to `chrome_insets` from the next frame,
    // so grow or shrink now and give the strip a second frame at the new band.
    let wanted = crate::chrome::titlebar_height(model, own);
    if wanted != model.titlebar_h(own) {
        model.set_titlebar_h(own, wanted);
        tx.wake_after(std::time::Duration::ZERO);
        chrome = true;
    }
    // A restore moved the active tab without a tx: bring it into view in the
    // strip, as selecting it from the vertical tab list does.
    if let Some(window) = model.window_mut(own) {
        if window.reveal_active {
            window.reveal_active = false;
            tx.scroll_into_view_in("tabs", format!("tab-{}", window.active));
        }
    }
    // Terminal damage is a state change too: on a resting wake Rune frames
    // only when poll reports one, so report any undrawn surface.
    chrome || model.shared.any_surface_dirty()
}

/// Rewrite what handover would save: tab index/window/shape/text, pane modes,
/// the mux session snapshot, the active surface. Runs only when something
/// marked the state dirty, so a no-op poll costs no walk here.
#[cfg(feature = "pty")]
pub(crate) fn refresh_handover_notes(model: &mut Model, own: crate::model::WindowId) {
    model
        .shared
        .handover_refreshes
        .fetch_add(1, Ordering::Relaxed);
    // The active surface first: the session snapshot below reads it for each
    // group's saved active window, and the exit hand-over reads it too, so
    // noting it after the snapshot would save the previous quit's focus.
    let active_surface = model
        .active_tab(own)
        .and_then(|tab| crate::tabs::surface_of(&tab));
    model.shared.note_active_surface(active_surface);
    let surfaces: Vec<SurfaceId> = model
        .windows
        .values()
        .flat_map(|window| &window.tabs)
        .flat_map(|tab| crate::tabs::surfaces_of(&tab.root))
        .collect();
    for (window_id, window) in &model.windows {
        for (index, tab) in window.tabs.iter().enumerate() {
            if let Some(surface) = crate::tabs::surface_of(tab) {
                model.shared.note_tab_index(surface, index);
                model.shared.note_tab_window(surface, *window_id);
            }
            let shape = crate::handover::encode_shape(&tab.root);
            crate::tabs::walk(&tab.root, &mut |leaf| {
                if leaf.surface != 0 {
                    model
                        .shared
                        .note_tab_shape(leaf.surface, leaf.id.0, shape.clone());
                }
            });
        }
    }
    model.shared.note_sessions(crate::mux::snapshot(model));
    for surface in surfaces {
        model.shared.note_tab_text(surface, model);
        if let Some(host) = model.terminal.get(surface) {
            model.shared.note_mode(surface, host.surface.full_mode());
        }
    }
}

/// The window `event` is for, when it names one. Quitting, clipboard writes
/// and the rest are the process's, and go to every window.
fn route(event: &HostEvent) -> Option<crate::model::Route> {
    match event {
        HostEvent::Action { id, .. } | HostEvent::Close(id) => {
            Some(crate::model::Route::Surface(*id))
        }
        HostEvent::Mux { group, .. } | HostEvent::MuxLost { group, .. } => {
            Some(crate::model::Route::Group(*group))
        }
        HostEvent::Running { window, .. } => Some(crate::model::Route::Window(*window)),
        HostEvent::Notification { surface: Some(id) } => Some(crate::model::Route::Surface(*id)),
        _ => None,
    }
}

fn apply(model: &mut Model, event: HostEvent, tx: &mut Tx) -> bool {
    match event {
        HostEvent::Quit => {
            // The one moment the notes are needed: made now from the model
            // as it is, rather than kept warm on every poll (Rune polls the
            // app on plain wakes, so poll has to stay cheap).
            #[cfg(feature = "pty")]
            refresh_handover_notes(model, 0);
            tx.quit();
            true
        }
        HostEvent::Action { id, action } => apply_action(model, id, action),
        HostEvent::Close(id) => drop_closed(model, id, tx),
        HostEvent::Notification { surface } => {
            surface.is_some_and(|id| crate::tabs::focus_surface(model, id, tx))
        }
        HostEvent::Mux { group, update } => crate::mux::apply(model, group, update, tx),
        HostEvent::MuxLost { group, reason } => crate::mux::lost(model, group, &reason, tx),
        HostEvent::Running {
            window,
            close,
            running,
        } => crate::closing::answered(model, window, close, running, tx),
        #[cfg(feature = "pty")]
        HostEvent::OpenUrl { url, .. } => {
            use rune_term_core::hyperlink::{open_decision, OpenDecision};
            match open_decision(&url) {
                OpenDecision::Open => {
                    if let Err(err) = tx.open_url(&url) {
                        eprintln!("not opening link {url}: {err}");
                    }
                }
                OpenDecision::Confirm => {
                    let window = crate::model::window_id(tx.window_key()).unwrap_or(0);
                    if let Some(w) = model.window_mut(window) {
                        w.pending_link_open = Some(url);
                    }
                }
                OpenDecision::Refuse => {}
            }
            tx.wake_after(std::time::Duration::ZERO);
            true
        }
        HostEvent::Clipboard { kind, text } => {
            record_clipboard_write(kind, &text);
            tx.copy(text);
            true
        }
        HostEvent::ClipboardRead { surface, read } => {
            crate::selection::on_clipboard_read(model, surface, read);
            true
        }
    }
}

/// The shell exited. Drop its leaf. The window closes with the last surface.
pub(crate) fn drop_closed(model: &mut Model, id: SurfaceId, tx: &mut Tx) -> bool {
    crate::closing::forget(model, |close| {
        matches!(close, crate::closing::Close::Pane(had) | crate::closing::Close::Tab(had) if had == id)
    });
    model.shared.forget(id);
    if model.terminal.remove(id).is_none() {
        return false;
    }
    forget_pane(model, id);
    // The window that owned the pane, before the leaf is detached from it.
    let window = model.window_of_surface(id).unwrap_or(0);
    drop_leaf(model, id);
    if model.window(window).is_none_or(|w| w.tabs.is_empty()) {
        // The window's last tab shell-exited: the window closes, as when its
        // last tab is closed from the strip, even while other windows stay.
        model.set_active(window, 0);
        if let Some(w) = model.window_mut(window) {
            w.tab_groups.clear();
        }
        tx.close_window();
    } else if model.terminal.is_empty() {
        tx.close_window();
    } else {
        crate::tabs::show_active(model, window);
        crate::tabs::focus_active(model, window, tx);
    }
    true
}

/// Drop everything kept per surface: a later surface may reuse the id, and
/// it must not start with the dead pane's records.
pub(crate) fn forget_pane(model: &mut Model, surface: SurfaceId) {
    model.pane_program.remove(&surface);
    model.paste_grant.remove(&surface);
    model.cwd_seen.remove(&surface);
}

fn drop_leaf(model: &mut Model, surface: SurfaceId) {
    let window = model.window_of_surface(surface).unwrap_or(0);
    let count = model.window(window).map_or(0, |w| w.tabs.len());
    for index in 0..count {
        let (root, neighbour, (cols, rows)) = {
            let tab = &model.window(window).expect("a window").tabs[index];
            let root = tab.root.clone();
            (
                root.clone(),
                split::neighbour(&root, surface),
                crate::chrome_view::node_cells(&root),
            )
        };
        match split::detach(root, surface) {
            split::Detach::Missing(_) => continue,
            split::Detach::Rest(root) => {
                let scaled = split::scale(&root, cols, rows);
                let tab = &mut model.window_mut(window).expect("a window").tabs[index];
                if !split::contains_leaf(&root, tab.focused) {
                    tab.focused = neighbour.unwrap_or_else(|| split::first_leaf(&root));
                }
                // The tab's rect is unchanged, so no layout pass would refit what is left.
                tab.root = scaled;
                return;
            }
            split::Detach::Empty => {
                let (left, active, group) = {
                    let w = model.window_mut(window).expect("a window");
                    let group = w.tabs[index].group;
                    w.tabs.remove(index);
                    (w.tabs.len(), w.active, group)
                };
                // The close button prunes here too; a shell exit must not
                // leave the group's label behind once its last tab is gone.
                if let Some(group) = group {
                    crate::tabs::prune_group(model, window, group);
                }
                model.set_active(window, crate::tabs::active_after_removal(active, index, left));
                return;
            }
        }
    }
}

fn apply_action(model: &mut Model, id: SurfaceId, action: Action) -> bool {
    match action {
        Action::SetTitle { title, .. } => {
            let changed = match model.terminal.get_mut(id) {
                Some(host) if host.title != title => {
                    host.title = title;
                    true
                }
                Some(_) => false,
                None => return false,
            };
            let followed = crate::tabs::follow_pane(model, id);
            #[cfg(feature = "pty")]
            model.shared.note_tab_text(id, model);
            changed || followed
        }
        Action::RingBell => {
            let Some(host) = model.terminal.get_mut(id) else {
                return false;
            };
            if host.bell {
                return false;
            }
            host.bell = true;
            true
        }
        Action::CursorBlinkingChange => {
            let Some(host) = model.terminal.get_mut(id) else {
                return false;
            };
            // The event says the blink mode changed, not which way: ask
            // the surface for its current mode instead of flipping a guess.
            host.blink = host.surface.cursor_blinks();
            true
        }
        Action::Progress { state, value } => {
            let Some(host) = model.terminal.get_mut(id) else {
                return false;
            };
            let next = Some(Progress { state, value });
            if host.progress == next {
                return false;
            }
            host.progress = next;
            true
        }
        Action::Notification { title, body } => {
            let window = model.window_of_surface(id).unwrap_or(0);
            crate::notify::post(model, window, id, title, body)
        }
        Action::ProgramStatus(event) => {
            let changed = match event {
                ProgramStatusEvent::Report(report) => {
                    let before = crate::tabs::shown_status(model, id);
                    if !model.pane_program.entry(id).or_default().report(&report) {
                        return false;
                    }
                    let pane_changed = crate::tabs::shown_status(model, id) != before;
                    let followed = crate::tabs::follow_pane(model, id);
                    crate::tabs::refresh_status(model, id) || followed || pane_changed
                }
                // A new prompt means the program that reported is gone: every
                // record it left goes, done and error included, and the title
                // it set goes back to the fallback (the shell now running).
                ProgramStatusEvent::PromptStart => {
                    let dropped = model.pane_program.entry(id).or_default().prompt_start();
                    let text = crate::tabs::reset_program_text(model, id);
                    crate::tabs::refresh_status(model, id) || dropped || text
                }
                ProgramStatusEvent::Reset => {
                    let text = crate::tabs::reset_program_text(model, id);
                    crate::tabs::refresh_status(model, id) || text
                }
            };
            #[cfg(feature = "pty")]
            model.shared.note_tab_text(id, model);
            changed
        }
        Action::CommandFinished { .. } => false,
        Action::ProgramResume(record) => {
            match model.pane_program.entry(id).or_default().resume(record) {
                crate::model::ResumeChange::Same => false,
                crate::model::ResumeChange::Kept => true,
                crate::model::ResumeChange::Gone => {
                    crate::tabs::reset_program_text(model, id);
                    crate::tabs::refresh_status(model, id);
                    #[cfg(feature = "pty")]
                    model.shared.note_tab_text(id, model);
                    true
                }
            }
        }
    }
}

#[cfg(all(test, not(feature = "pty")))]
static CLIPBOARD_WRITE: Mutex<Option<(ClipboardType, String)>> = Mutex::new(None);

#[cfg(all(test, not(feature = "pty")))]
fn record_clipboard_write(kind: ClipboardType, text: &str) {
    *CLIPBOARD_WRITE.lock().expect("clipboard write") = Some((kind, text.to_owned()));
}

#[cfg(any(not(test), feature = "pty"))]
fn record_clipboard_write(_kind: ClipboardType, _text: &str) {}

#[cfg(all(test, not(feature = "pty")))]
mod tests {
    use super::*;
    use crate::chrome::Node;
    use crate::model;
    use crate::split::Axis;
    use rune::{Env, Runtime, Shell};
    use term_vt::{ProgramState, ProgramStatus};

    /// The hand-over waits for a synchronized frame to end and the output
    /// to stop, and never longer than its bound.
    #[test]
    fn settling_waits_for_a_frame_to_end_and_the_output_to_stop() {
        let started = std::time::Instant::now();
        let syncing_until = started + std::time::Duration::from_millis(20);
        let busy_until = started + std::time::Duration::from_millis(40);
        let mut calls = 0usize;
        settle(
            || std::time::Instant::now() < syncing_until,
            || {
                calls += 1;
                if std::time::Instant::now() < busy_until {
                    calls
                } else {
                    0
                }
            },
            std::time::Duration::from_millis(200),
        );
        let waited = started.elapsed();
        assert!(
            waited >= std::time::Duration::from_millis(40),
            "returned while output was still coming: {waited:?}"
        );
        assert!(
            waited < std::time::Duration::from_millis(200),
            "not bounded: {waited:?}"
        );
    }

    fn host() -> Model {
        let mut model = model::init();
        setup(&mut model, std::sync::Arc::new(|| {}));
        model
    }

    /// A restore that moved the active tab asks the next poll to scroll the
    /// strip to it, and the poll consumes the request once.
    #[test]
    fn poll_reveals_the_active_tab_once_a_restore_asked() {
        let mut model = host();
        model.window_mut(0).expect("a window").reveal_active = true;
        let mut rt = Runtime::new(
            model,
            crate::chrome::view,
            (800.0, 500.0),
            Env::new(true, 1.0),
        );
        rt.update(|model, tx| {
            poll(model, 0.0, tx);
            assert!(
                !model.window(0).expect("a window").reveal_active,
                "the poll consumed the reveal"
            );
        });
    }

    fn latch(model: Model, expect_chrome: bool) -> Runtime<Model> {
        let mut rt = Runtime::new(
            model,
            crate::chrome::view,
            (800.0, 500.0),
            Env::new(true, 1.0),
        );
        rt.update(|model, tx| {
            assert_eq!(poll(model, 0.0, tx), expect_chrome);
        });
        rt
    }

    #[test]
    fn osc52_stores_the_payload_on_the_clipboard() {
        *CLIPBOARD_WRITE.lock().expect("clipboard write") = None;
        let mut model = model::init();
        setup(&mut model, std::sync::Arc::new(|| {}));
        {
            let host = model.terminal.focus_primary_mut().unwrap();
            // "hello" in base64. The child asks the host to store it.
            host.surface.inject_output(b"\x1b]52;c;aGVsbG8=\x07");
        }
        let mut tx = Tx::default();
        poll(&mut model, 0.0, &mut tx);
        assert_eq!(
            *CLIPBOARD_WRITE.lock().expect("clipboard write"),
            Some((ClipboardType::Clipboard, "hello".to_owned()))
        );
    }

    #[test]
    fn osc7577_keeps_and_clears_the_pane_resume_record() {
        let mut model = model::init();
        setup(&mut model, std::sync::Arc::new(|| {}));
        let surface = model.terminal.focus_primary().unwrap().surface.id();

        // argv `vibe --resume s1` and cwd `/tmp`, both base64.
        model.terminal.focus_primary_mut().unwrap().surface.inject_output(
            b"\x1b]7577;pid=70860:time=1:argv=dmliZQ==,LS1yZXN1bWU=,czE=:cwd=L3RtcA==:mac=ff\x07",
        );
        assert!(poll(&mut model, 0.0, &mut Tx::default()));
        let record = model
            .pane_program
            .get(&surface)
            .and_then(|program| program.resume.as_ref())
            .expect("the record");
        assert_eq!(
            record.argv,
            vec!["vibe".to_owned(), "--resume".to_owned(), "s1".to_owned()]
        );
        assert_eq!(record.cwd.as_deref(), Some("/tmp"));

        // A status report from the same program, then its exit: the
        // `clear=1` record drops both the resume record and the status.
        model
            .terminal
            .focus_primary_mut()
            .unwrap()
            .surface
            .inject_output(b"\x1b]7501;state=idle:app=vibe\x07");
        assert!(poll(&mut model, 0.0, &mut Tx::default()));
        assert!(model
            .pane_program
            .get(&surface)
            .is_some_and(|program| program.status.is_some()));

        model
            .terminal
            .focus_primary_mut()
            .unwrap()
            .surface
            .inject_output(b"\x1b]7577;clear=1\x07");
        assert!(poll(&mut model, 0.0, &mut Tx::default()));
        assert!(model
            .pane_program
            .get(&surface)
            .is_none_or(|program| program.resume.is_none()));
        assert!(
            model
                .pane_program
                .get(&surface)
                .and_then(|program| program.status.as_ref())
                .is_none(),
            "the exiting program's status is dropped too"
        );
    }

    #[test]
    fn an_inherited_cwd_wins_over_the_profile_directory() {
        let mut model = model::init();
        setup(&mut model, std::sync::Arc::new(|| {}));
        let profile = model.config.default_profile_name().to_owned();
        model.config.profile_mut(&profile).unwrap().cwd = Some("/srv/app".into());
        let desc = open_desc(&model, &profile, 0, 0, Some("/tmp/inherited"));
        assert_eq!(desc.working_dir.as_deref(), Some("/tmp/inherited"));
        let desc = open_desc(&model, &profile, 0, 0, None);
        assert_eq!(desc.working_dir.as_deref(), Some("/srv/app"));
    }

    #[test]
    fn osc9_and_777_post_notifications_for_the_owning_tab() {
        let _guard = crate::notify::TEST_LOCK
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let mut model = model::init();
        setup(&mut model, std::sync::Arc::new(|| {}));
        let surface = model.terminal.focus_primary().unwrap().surface.id();
        model
            .terminal
            .focus_primary_mut()
            .unwrap()
            .surface
            .inject_output(b"\x1b]9;done\x07");
        assert!(poll(&mut model, 0.0, &mut Tx::default()));
        assert_eq!(
            crate::notify::take_posted(surface),
            Some((String::new(), "done".into(), "rune-term".into()))
        );
        assert_eq!(
            model.notifications.get(&surface),
            Some(&(String::new(), "done".into()))
        );
        assert_eq!(model.window(0).unwrap().notices.len(), 1);
        assert_eq!(model.window(0).unwrap().notices[0].title, "done");
        assert!(model.window(0).unwrap().notices[0].detail.is_empty());

        model
            .terminal
            .focus_primary_mut()
            .unwrap()
            .surface
            .inject_output(b"\x1b]777;notify;Build;the body\x07");
        assert!(poll(&mut model, 0.0, &mut Tx::default()));
        assert_eq!(
            crate::notify::take_posted(surface),
            Some(("Build".into(), "the body".into(), "rune-term".into()))
        );
        assert_eq!(
            model.notifications.get(&surface),
            Some(&("Build".into(), "the body".into()))
        );
        assert_eq!(model.window(0).unwrap().notices.len(), 2);
        assert_eq!(model.window(0).unwrap().notices[1].title, "Build");
        assert_eq!(model.window(0).unwrap().notices[1].detail, "the body");
    }

    /// An event for a surface no tab of this window shows is dropped whole:
    /// another window owns it, and this one must not act on it.
    #[test]
    fn an_event_for_another_windows_surface_waits_for_that_window() {
        let mut model = model::init();
        setup(&mut model, std::sync::Arc::new(|| {}));
        let surface = model.terminal.focus_primary().unwrap().surface.id();
        // A second window owns a surface the first does not show.
        let other = model.open_window(model.tab(0, 0).expect("the tab"), 38.0);
        assert_eq!(other, 1);
        let elsewhere = surface + 1000;
        let copy = model.tab(0, 0).expect("the tab");
        model.window_mut(other).unwrap().tabs.push(copy);
        model
            .window_mut(other)
            .unwrap()
            .tabs
            .last_mut()
            .unwrap()
            .root = crate::chrome::Node::Leaf(crate::chrome::Leaf {
            id: crate::chrome::LeafId(99),
            surface: elsewhere,
            mark: 99,
            cols: 80,
            rows: 24,
        });
        model.shared.delegate().action(
            elsewhere,
            Action::SetTitle {
                title: "theirs".to_owned(),
                subtitle: None,
            },
        );
        // This turn is window 0's, so the event stays queued for window 1.
        poll(&mut model, 0.0, &mut Tx::default());
        assert_eq!(
            model.shared.events_len(),
            1,
            "another window's event is put back, not applied"
        );
        let tab = model.active_tab(0).expect("the tab");
        assert_ne!(tab.title, "theirs");
    }

    /// An answer for a window whose group vanished is kept for that window,
    /// not dropped with the group.
    #[test]
    fn a_running_answer_keeps_its_window_after_its_group_is_gone() {
        let mut model = host();
        let other = model.open_window(model.tab(0, 0).expect("the tab"), 38.0);
        model.shared.push_running(
            other,
            crate::closing::Close::SessionPane {
                group: crate::chrome::TabGroupId(9),
                pane: 1,
            },
            vec!["vim".to_owned()],
        );
        // This turn is window 0's; the answer belongs to window 1.
        poll(&mut model, 0.0, &mut Tx::default());
        assert_eq!(
            model.shared.events_len(),
            1,
            "the answer waits for its window"
        );
        assert!(model.window(0).unwrap().closing.is_none());
        assert!(model.window(other).unwrap().closing.is_none());
    }

    #[test]
    fn program_status_drives_the_tab_status_and_lifecycle_clears_it() {
        let mut model = model::init();
        setup(&mut model, std::sync::Arc::new(|| {}));
        let surface = model.terminal.focus_primary().unwrap().surface.id();
        let report = |state| ProgramStatus {
            state,
            kind: None,
            app: Some("opencode".to_owned()),
            msg: Some("reading files".to_owned()),
            title: None,
            progress: None,
            id: None,
        };
        let send = |model: &mut Model, event: Action| {
            model.shared.delegate().action(surface, event);
            poll(model, 0.0, &mut Tx::default())
        };
        let ps = |event| Action::ProgramStatus(event);

        assert!(send(
            &mut model,
            ps(ProgramStatusEvent::Report(report(ProgramState::Working))),
        ));
        // A program sets its own title while it runs.
        assert!(send(
            &mut model,
            Action::SetTitle {
                title: "Claude Code".to_owned(),
                subtitle: None,
            },
        ));
        assert_eq!(model.window(0).unwrap().tabs[0].title, "Claude Code");
        assert_eq!(
            model.window(0).unwrap().tabs[0].mru,
            Some(surface),
            "the reporting pane is followed"
        );
        let tab = model.tab(0, 0).expect("the tab");
        let status = tab.status.as_ref().expect("working status");
        assert_eq!(status.subtitle, "working · opencode");
        assert_eq!(status.indicator, "working");
        assert_eq!(status.color, Some(0xFF_95_00));
        assert_eq!(status.detail, "reading files");
        assert!(
            status.title.is_empty(),
            "a report without a title keeps the OSC one"
        );

        assert!(send(&mut model, ps(ProgramStatusEvent::PromptStart)));
        assert!(
            model.window(0).unwrap().tabs[0].status.is_none(),
            "a prompt drops working status"
        );
        assert!(
            model.window(0).unwrap().tabs[0].title.is_empty(),
            "a prompt clears the program's title, so the caption falls back"
        );

        assert!(send(
            &mut model,
            ps(ProgramStatusEvent::Report(report(ProgramState::Done))),
        ));
        assert_eq!(
            model.window(0).unwrap().tabs[0]
                .status
                .as_ref()
                .map(|s| s.indicator.as_str()),
            Some("done")
        );
        // The program exiting brings the shell's prompt back, and that drops
        // even a done status: the subtitle area resets on exit.
        assert!(send(&mut model, ps(ProgramStatusEvent::PromptStart)));
        assert!(
            model.window(0).unwrap().tabs[0].status.is_none(),
            "a prompt drops done status too"
        );

        assert!(send(
            &mut model,
            ps(ProgramStatusEvent::Report(report(ProgramState::Working))),
        ));
        assert!(send(&mut model, ps(ProgramStatusEvent::Reset)));
        assert!(
            model.window(0).unwrap().tabs[0].status.is_none(),
            "a reset clears every status"
        );
    }

    /// A program's OSC 7501 `title` names the tab, ahead of its OSC 2 title;
    /// a record without one leaves the OSC title showing.
    #[test]
    fn a_status_title_names_the_tab_ahead_of_the_osc_title() {
        let mut model = model::init();
        setup(&mut model, std::sync::Arc::new(|| {}));
        let surface = model.terminal.focus_primary().unwrap().surface.id();
        let send = |model: &mut Model, event: Action| {
            model.shared.delegate().action(surface, event);
            poll(model, 0.0, &mut Tx::default())
        };
        let report = |title: Option<&str>| ProgramStatus {
            state: ProgramState::Working,
            kind: None,
            app: Some("maki".to_owned()),
            msg: None,
            title: title.map(str::to_owned),
            progress: None,
            id: None,
        };
        assert!(send(
            &mut model,
            Action::SetTitle {
                title: "OSC name".to_owned(),
                subtitle: None,
            },
        ));
        assert_eq!(crate::chrome::caption_for_test(&model, 0), "OSC name");
        assert!(send(
            &mut model,
            Action::ProgramStatus(ProgramStatusEvent::Report(report(Some("maki session")))),
        ));
        assert_eq!(
            crate::chrome::caption_for_test(&model, 0),
            "maki session",
            "the record's title wins while it is set"
        );
        assert!(send(
            &mut model,
            Action::ProgramStatus(ProgramStatusEvent::Report(report(None))),
        ));
        assert_eq!(
            crate::chrome::caption_for_test(&model, 0),
            "OSC name",
            "without a record title the OSC title shows again"
        );
    }

    #[test]
    fn a_clear_silences_the_final_report_of_the_exited_program() {
        let mut model = model::init();
        setup(&mut model, std::sync::Arc::new(|| {}));
        let surface = model.terminal.focus_primary().unwrap().surface.id();
        let send = |model: &mut Model, event: Action| {
            model.shared.delegate().action(surface, event);
            poll(model, 0.0, &mut Tx::default())
        };
        let report = ProgramStatus {
            state: ProgramState::Idle,
            kind: None,
            app: Some("vibe".to_owned()),
            msg: None,
            title: None,
            progress: None,
            id: None,
        };
        assert!(send(
            &mut model,
            Action::ProgramStatus(ProgramStatusEvent::Report(report.clone())),
        ));
        assert!(model.window(0).unwrap().tabs[0].status.is_some());
        // User exit: 7577 clear=1, then vibe's trailing idle report.
        assert!(send(
            &mut model,
            Action::ProgramResume(term_vt::ProgramResume {
                pid: Some(1),
                time: None,
                argv: vec![],
                cwd: None,
                mac: None,
                clear: true,
            }),
        ));
        assert!(
            model.window(0).unwrap().tabs[0].status.is_none(),
            "the clear drops the status"
        );
        assert!(!send(
            &mut model,
            Action::ProgramStatus(ProgramStatusEvent::Report(report)),
        ));
        assert!(
            model.window(0).unwrap().tabs[0].status.is_none(),
            "the exited program's final report is stale and ignored"
        );
        // A new prompt re-enables reporting for whatever runs next. It need
        // not report a chrome change: the clear above left nothing to drop.
        send(
            &mut model,
            Action::ProgramStatus(ProgramStatusEvent::PromptStart),
        );
        assert!(send(
            &mut model,
            Action::ProgramStatus(ProgramStatusEvent::Report(ProgramStatus {
                state: ProgramState::Working,
                ..report_for("vibe")
            })),
        ));
        assert_eq!(
            model.window(0).unwrap().tabs[0]
                .status
                .as_ref()
                .map(|s| s.indicator.as_str()),
            Some("working")
        );
    }

    #[test]
    fn a_nested_only_report_drives_the_tab_status() {
        let mut model = model::init();
        setup(&mut model, std::sync::Arc::new(|| {}));
        let surface = model.terminal.focus_primary().unwrap().surface.id();
        let send = |model: &mut Model, report: ProgramStatus| {
            model.shared.delegate().action(
                surface,
                Action::ProgramStatus(ProgramStatusEvent::Report(report)),
            );
            poll(model, 0.0, &mut Tx::default())
        };
        let nested = ProgramStatus {
            state: ProgramState::Working,
            id: Some("3".to_owned()),
            ..report_for("maki")
        };
        assert!(send(&mut model, nested.clone()));
        assert_eq!(
            model.window(0).unwrap().tabs[0]
                .status
                .as_ref()
                .map(|s| s.subtitle.as_str()),
            Some("working · maki"),
            "a report with only a nested record still describes the tab"
        );

        assert!(send(&mut model, report_for("opencode")));
        assert_eq!(
            model.window(0).unwrap().tabs[0]
                .status
                .as_ref()
                .map(|s| s.subtitle.as_str()),
            Some("idle · opencode"),
            "the root record wins over a nested one"
        );

        send(
            &mut model,
            ProgramStatus {
                state: ProgramState::Clear,
                ..nested
            },
        );
        assert_eq!(
            model.window(0).unwrap().tabs[0]
                .status
                .as_ref()
                .map(|s| s.subtitle.as_str()),
            Some("idle · opencode"),
            "clearing the nested record leaves the root alone"
        );

        send(
            &mut model,
            ProgramStatus {
                state: ProgramState::Clear,
                ..report_for("opencode")
            },
        );
        assert!(
            model.window(0).unwrap().tabs[0].status.is_none(),
            "the root clear drops every record beneath it"
        );
    }

    fn two_panes_in_one_tab() -> (Model, SurfaceId, SurfaceId) {
        let mut model = host();
        assert!(crate::chrome_view::split_focused(&mut model, 0, Axis::Horizontal));
        let (left, right) = match &model.window(0).unwrap().tabs[0].root {
            Node::Split { left, right, .. } => match (left.as_ref(), right.as_ref()) {
                (Node::Leaf(l), Node::Leaf(r)) => (l.surface, r.surface),
                other => panic!("expected two leaves, got {other:?}"),
            },
            other => panic!("expected a split, got {other:?}"),
        };
        (model, left, right)
    }

    /// A click on a system notification reaches the window that owns the
    /// surface it names and focuses that pane.
    #[test]
    fn a_notification_click_focuses_its_surface() {
        let (mut model, left, right) = two_panes_in_one_tab();
        let focused_surface = |model: &Model| {
            let tab = &model.window(0).unwrap().tabs[0];
            let mut found = None;
            crate::tabs::walk(&tab.root, &mut |leaf| {
                if leaf.id == tab.focused {
                    found = Some(leaf.surface);
                }
            });
            found
        };
        assert_eq!(focused_surface(&model), Some(right));
        model.shared.push(HostEvent::Notification {
            surface: Some(left),
        });
        poll(&mut model, 0.0, &mut Tx::default());
        assert_eq!(focused_surface(&model), Some(left));
    }

    fn send(model: &mut Model, surface: SurfaceId, report: ProgramStatus) {
        model.shared.delegate().action(
            surface,
            Action::ProgramStatus(ProgramStatusEvent::Report(report)),
        );
        poll(model, 0.0, &mut Tx::default());
    }

    fn worked(id: Option<&str>) -> ProgramStatus {
        ProgramStatus {
            state: ProgramState::Working,
            id: id.map(str::to_owned),
            ..report_for("maki")
        }
    }

    fn cleared(id: Option<&str>) -> ProgramStatus {
        ProgramStatus {
            state: ProgramState::Clear,
            id: id.map(str::to_owned),
            ..report_for("maki")
        }
    }

    #[test]
    fn a_root_clear_from_one_pane_keeps_another_panes_status() {
        let (mut model, left, right) = two_panes_in_one_tab();
        send(&mut model, left, worked(None));
        send(&mut model, right, worked(None));
        send(&mut model, left, cleared(None));
        assert!(
            model.window(0).unwrap().tabs[0].status.is_some(),
            "quitting one pane must not clear the other pane's status"
        );
    }

    #[test]
    fn a_nested_clear_from_one_pane_keeps_another_panes_status() {
        let (mut model, left, right) = two_panes_in_one_tab();
        send(&mut model, left, worked(Some("1")));
        send(&mut model, right, worked(Some("2")));
        send(&mut model, left, cleared(Some("1")));
        assert!(
            model.window(0).unwrap().tabs[0].status.is_some(),
            "clearing one pane's record must not clear the other pane's status"
        );
    }

    fn report_for(app: &str) -> ProgramStatus {
        ProgramStatus {
            state: ProgramState::Idle,
            kind: None,
            app: Some(app.to_owned()),
            msg: None,
            title: None,
            progress: None,
            id: None,
        }
    }

    #[test]
    fn notification_settings_gate_both_surfaces() {
        let _guard = crate::notify::TEST_LOCK
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let mut model = model::init();
        setup(&mut model, std::sync::Arc::new(|| {}));
        model.config.settings.in_app_notifications = false;
        model.config.settings.system_notifications = false;
        let surface = model.terminal.focus_primary().unwrap().surface.id();

        model
            .terminal
            .focus_primary_mut()
            .unwrap()
            .surface
            .inject_output(b"\x1b]9;quiet\x07");
        // Poll applies the event; its return also reports undrawn terminal
        // damage now, so only the gating below is asserted here.
        poll(&mut model, 0.0, &mut Tx::default());
        assert!(model.window(0).unwrap().notices.is_empty(), "no window toast");
        assert!(
            crate::notify::take_posted(surface).is_none(),
            "no system post"
        );
        assert_eq!(
            model.notifications.get(&surface),
            Some(&(String::new(), "quiet".into())),
            "the pane still keeps what it sent"
        );
    }

    #[test]
    fn the_last_shell_closes_the_window() {
        let model = host();
        let id = model.terminal.focus_primary().unwrap().surface.id();
        model.shared.delegate().close_surface(id);
        let rt = latch(model, true);
        assert!(rt.state.terminal.focus_primary().is_none());
        assert!(rt.state.window(0).unwrap().tabs.is_empty());
        assert_eq!(rt.shell_request, Some(Shell::Close));
    }

    #[test]
    fn a_shell_exit_closes_the_window_whose_last_tab_it_was() {
        let mut model = host();
        let primary = model.terminal.focus_primary().unwrap().surface.id();
        // A second window with a tab and pane of its own, so the terminal
        // does not empty when the primary window's shell exits.
        let (leaf, mark) = crate::tabs::next_ids(&model);
        let surface = open_bare(&mut model, mark, 80, 24, &term_vt::SurfaceDesc::default());
        let tab = crate::chrome::Tab {
            title: String::new(),
            profile: model.config.default_profile_name().to_owned(),
            root: Node::Leaf(crate::chrome::Leaf {
                id: crate::chrome::LeafId(leaf),
                surface: surface.id(),
                mark,
                cols: 80,
                rows: 24,
            }),
            focused: crate::chrome::LeafId(leaf),
            group: None,
            window: None,
            window_name: None,
            fit: None,
            status: None,
            mru: None,
        };
        let other = model.open_window(tab, 38.0);
        model.shared.delegate().close_surface(primary);
        let rt = latch(model, true);
        assert_eq!(
            rt.shell_request,
            Some(Shell::Close),
            "the emptied window stayed open"
        );
        assert!(rt.state.window(0).unwrap().tabs.is_empty());
        assert_eq!(
            rt.state.window(other).unwrap().tabs.len(),
            1,
            "the other window lost its tab"
        );
    }

    #[test]
    fn a_remaining_pane_keeps_the_window() {
        let mut model = host();
        assert!(crate::chrome_view::split_focused(
            &mut model,
            0,
            Axis::Horizontal
        ));
        let right = match &model.window(0).unwrap().tabs[0].root {
            Node::Split { right, .. } => match right.as_ref() {
                Node::Leaf(leaf) => leaf.surface,
                other => panic!("expected the new leaf, got {other:?}"),
            },
            other => panic!("expected a split, got {other:?}"),
        };
        let left = model.terminal.focus_primary().unwrap().surface.id();
        assert_ne!(left, right);
        model.shared.delegate().close_surface(right);
        let rt = latch(model, true);
        assert!(rt.shell_request.is_none());
        assert_eq!(rt.state.terminal.len(), 1);
        assert_eq!(rt.state.terminal.focus_primary().unwrap().surface.id(), left);
        assert!(matches!(
            rt.state.window(0).unwrap().tabs[0].root,
            Node::Leaf(_)
        ));
        assert_eq!(
            rt.state.window(0).unwrap().tabs[0].focused,
            crate::chrome::LEAF
        );
    }

    #[test]
    fn a_shell_exit_prunes_the_group_label_its_last_tab_leaves() {
        let mut model = host();
        let profile = model.config.default_profile_name().to_owned();
        model.config.profile_mut(&profile).unwrap().group = Some("work".to_owned());
        assert!(crate::tabs::open(&mut model, 0));
        let grouped =
            crate::tabs::surface_of(&model.window(0).unwrap().tabs[1]).expect("the new tab's pane");
        assert!(model.window(0).unwrap().tabs[1].group.is_some());
        assert_eq!(model.window(0).unwrap().tab_groups.len(), 1);
        model.shared.delegate().close_surface(grouped);
        let rt = latch(model, true);
        assert_eq!(rt.state.window(0).unwrap().tabs.len(), 1);
        assert!(
            rt.state.window(0).unwrap().tab_groups.is_empty(),
            "the group label lingered after its last tab exited"
        );
    }

    #[test]
    fn an_unknown_close_leaves_the_window() {
        let model = host();
        model.shared.delegate().close_surface(usize::MAX);
        let rt = latch(model, false);
        assert!(rt.shell_request.is_none());
        assert_eq!(rt.state.terminal.len(), 1);
        assert_eq!(rt.state.window(0).unwrap().tabs.len(), 1);
    }

    #[test]
    fn closing_focused_leaf_in_split_moves_focus_and_shown_surface() {
        let mut model = host();
        assert!(crate::chrome_view::split_focused(
            &mut model,
            0,
            Axis::Horizontal
        ));
        let (left_surface, right_surface, right_id) = match &model.window(0).unwrap().tabs[0].root {
            Node::Split { left, right, .. } => {
                let (left, right) = match (left.as_ref(), right.as_ref()) {
                    (Node::Leaf(l), Node::Leaf(r)) => (l, r),
                    other => panic!("expected two leaves, got {other:?}"),
                };
                (left.surface, right.surface, right.id)
            }
            other => panic!("expected a split, got {other:?}"),
        };
        assert!(!crate::chrome_view::focus_leaf(
            &mut model,
            0,
            right_id,
            &mut rune::Tx::default()
        ));
        assert_eq!(model.terminal.focus_shown_id(), Some(right_surface));
        model.shared.delegate().close_surface(right_surface);
        let rt = latch(model, true);
        assert!(rt.shell_request.is_none());
        assert_eq!(rt.state.terminal.len(), 1);
        assert_eq!(rt.state.terminal.focus_shown_id(), Some(left_surface));
        let tab = rt.state.tab(0, 0).expect("the remaining tab");
        match &tab.root {
            Node::Leaf(leaf) => {
                assert_eq!(leaf.surface, left_surface);
                assert_eq!(tab.focused, leaf.id);
            }
            other => panic!("expected one remaining leaf, got {other:?}"),
        }
    }

    #[test]
    fn removing_the_shown_surface_reports_focus_to_the_pane_that_replaces_it() {
        let mut model = host();
        let first = model.terminal.focus_primary().unwrap().surface.id();
        assert!(crate::chrome_view::split_focused(
            &mut model,
            0,
            Axis::Horizontal
        ));
        let second =
            crate::tabs::surface_of(&model.window(0).unwrap().tabs[0]).expect("split surface");
        crate::tabs::show_active(&mut model, 0);
        for id in [first, second] {
            let host = model.terminal.get_mut(id).expect("pane");
            host.surface.inject_output(b"\x1b[?1004h");
        }
        // The split already focused the new pane: drain that before the removal.
        model.shared.take_output();
        model.terminal.remove(second);
        // The removed pane is told it lost focus; what is left has none yet.
        assert_eq!(model.shared.take_output(), b"\x1b[O");
        model.terminal.show_focus(first);
        assert_eq!(model.shared.take_output(), b"\x1b[I");
    }

    #[test]
    fn a_blink_mode_change_reads_the_surface_instead_of_flipping() {
        let mut model = host();
        let id = model.terminal.focus_primary().unwrap().surface.id();
        let surface = Arc::clone(&model.terminal.focus_primary().unwrap().surface);
        surface.inject_output(b"\x1b[?12h");
        assert!(apply_action(&mut model, id, Action::CursorBlinkingChange));
        assert!(model.terminal.get(id).unwrap().blink);
        // A second event with the mode still on must not flip it off.
        assert!(apply_action(&mut model, id, Action::CursorBlinkingChange));
        assert!(model.terminal.get(id).unwrap().blink);
        surface.inject_output(b"\x1b[?12l");
        assert!(apply_action(&mut model, id, Action::CursorBlinkingChange));
        assert!(!model.terminal.get(id).unwrap().blink);
    }

    #[test]
    fn closing_shell_in_background_tab_updates_that_tab() {
        let mut model = host();
        assert!(crate::tabs::open(&mut model, 0));
        assert!(crate::tabs::select(&mut model, 0, 0));
        let bg_surface =
            crate::tabs::surface_of(&model.window(0).unwrap().tabs[1]).expect("bg tab surface");
        let active_surface =
            crate::tabs::surface_of(&model.window(0).unwrap().tabs[0]).expect("active tab surface");
        model.shared.delegate().close_surface(bg_surface);
        let rt = latch(model, true);
        assert!(rt.shell_request.is_none());
        assert_eq!(rt.state.window(0).unwrap().tabs.len(), 1);
        assert_eq!(rt.state.active(0), 0);
        assert_eq!(rt.state.terminal.len(), 1);
        assert_eq!(rt.state.terminal.focus_shown_id(), Some(active_surface));
        assert_eq!(
            crate::tabs::surface_of(&rt.state.window(0).unwrap().tabs[0]),
            Some(active_surface)
        );
    }
}

#[cfg(all(test, feature = "pty"))]
mod pty_tests {
    use super::*;
    use std::os::fd::{AsRawFd, FromRawFd};

    /// The quit event, one of the places the handover notes are made.
    fn quit(model: &mut Model) {
        model.shared.push(HostEvent::Quit);
        poll(model, 0.0, &mut Tx::default());
    }
    use crate::model;
    use std::time::{Duration, Instant};

    /// A quit request makes the notes too: a Cmd-Q or a window close would
    /// otherwise hand over a mode of 0 and no tab tree.
    #[test]
    fn a_quit_request_makes_the_notes() {
        let mut model = crate::model::init();
        setup(&mut model, std::sync::Arc::new(|| {}));
        let surface = model
            .terminal
            .focus_primary()
            .expect("a surface")
            .surface
            .id();
        model
            .terminal
            .focus_primary_mut()
            .expect("a surface")
            .surface
            .inject_output(b"\x1b[?1000h");
        assert_eq!(model.shared.mode_of(surface), 0, "nothing noted yet");
        let _ = crate::app::before_quit(&mut model, &mut Tx::default());
        assert_ne!(model.shared.mode_of(surface), 0, "the state was noted");
    }

    /// The local cwd source: the foreground process's cwd on the pane's
    /// pty, no OSC 7 needed — what the grouped caption shows.
    #[test]
    fn a_links_cwd_is_the_foreground_process_cwd() {
        let (shared, _engine, surface) = shell("sleep 5");
        let mut dir = None;
        for _ in 0..20 {
            dir = shared.cwd_of(surface.id());
            if dir.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let dir = dir.expect("foreground-process cwd");
        assert_eq!(
            std::fs::canonicalize(&dir).ok().as_deref(),
            std::env::current_dir().ok().as_deref()
        );
    }

    fn shell(script: &str) -> (Arc<Shared>, term_vt::Engine, Arc<term_vt::Surface>) {
        let shared = Shared::new();
        let engine = term_vt::Engine::new(shared.delegate());
        let desc = SurfaceDesc {
            shell: Some("/bin/sh".to_owned()),
            args: vec!["-c".to_owned(), script.to_owned()],
            ..SurfaceDesc::default()
        };
        let surface = Arc::new(engine.create_surface(&desc).expect("surface"));
        let link = crate::link::PtyLink::spawn(Arc::clone(&surface), &desc, Arc::clone(&shared))
            .expect("spawn");
        shared.insert_link(surface.id(), link);
        (shared, engine, surface)
    }

    fn within(secs: u64, mut done: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < deadline {
            if done() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    fn closes(shared: &Shared, id: SurfaceId) -> bool {
        within(5, || {
            shared
                .take_events()
                .iter()
                .any(|event| matches!(event, HostEvent::Close(closed) if *closed == id))
        })
    }

    #[test]
    fn a_shell_answers_through_the_link_and_its_exit_closes_the_pane() {
        let (shared, _engine, surface) = shell(r#"read line; printf 'got:%s' "$line""#);
        // A key leaves through the delegate's output, which the link writes to the shell.
        surface.text("hi\r");
        assert!(
            closes(&shared, surface.id()),
            "the shell's exit did not close the pane"
        );
        let mut render = RenderState::new(&surface);
        render.update();
        let shown = (0..render.lines()).any(|line| render.text_row(line).contains("got:hi"));
        assert!(shown, "the shell's answer did not reach the grid");
    }

    /// macOS revokes the terminal when the shell, its session leader, exits.
    #[test]
    fn a_job_that_outlives_the_shell_does_not_keep_the_pane() {
        let (shared, _engine, surface) =
            shell(r#"set -m; (trap '' HUP; exec sleep 10) & printf done"#);
        assert!(
            closes(&shared, surface.id()),
            "the pane waited for the background job"
        );
    }

    /// Terminal damage must count as a state change: on a resting wake Rune
    /// frames only when poll reports one, so a raised surface makes poll
    /// return true even when no chrome changed.
    #[test]
    fn a_raised_surface_makes_poll_report_a_change() {
        let mut model = model::init();
        setup(&mut model, std::sync::Arc::new(|| {}));
        let surface = model.terminal.focus_primary().unwrap().surface.id();
        assert!(
            !poll(&mut model, 0.0, &mut Tx::default()),
            "nothing dirty yet"
        );
        model.shared.raise(surface);
        assert!(
            poll(&mut model, 0.0, &mut Tx::default()),
            "undrawn terminal damage must make poll report a change"
        );
    }

    #[test]
    fn poll_snapshots_tab_text_for_handover() {
        let mut model = model::init();
        setup(&mut model, std::sync::Arc::new(|| {}));
        let surface = model.terminal.focus_primary().unwrap().surface.id();
        model.terminal.get_mut(surface).unwrap().title = "kept title".to_owned();
        crate::tabs::follow_pane(&mut model, surface);
        model.pane_program.entry(surface).or_default().status =
            Some(crate::chrome::TabStatus {
                subtitle: "kept subtitle".to_owned(),
                ..crate::chrome::TabStatus::default()
            });
        crate::tabs::refresh_status(&mut model, surface);
        quit(&mut model);
        let (title, status) = model.shared.tab_text(surface);
        assert_eq!(title, "kept title");
        let status: crate::chrome::TabStatus = serde_json::from_str(&status).expect("the status");
        assert_eq!(status.subtitle, "kept subtitle");
    }

    /// A tab that clears its text must not come back with the old one: the
    /// snapshot is overwritten, not left alone.
    #[test]
    fn a_cleared_tab_text_replaces_the_snapshot() {
        let mut model = model::init();
        setup(&mut model, std::sync::Arc::new(|| {}));
        let surface = model.terminal.focus_primary().unwrap().surface.id();
        model.terminal.get_mut(surface).unwrap().title = "kept title".to_owned();
        crate::tabs::follow_pane(&mut model, surface);
        quit(&mut model);
        assert_eq!(model.shared.tab_text(surface).0, "kept title");
        crate::tabs::reset_program_text(&mut model, surface);
        quit(&mut model);
        assert_eq!(
            model.shared.tab_text(surface),
            (String::new(), String::new())
        );
    }

    #[test]
    fn a_shell_at_its_prompt_runs_nothing_and_a_job_in_front_is_named() {
        let (shared, _engine, idle) = shell("read line");
        assert!(within(5, || shared
            .links
            .lock()
            .unwrap()
            .contains_key(&idle.id())));
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(shared.running(idle.id()), None);
        let (shared, _engine, busy) = shell("set -m; sleep 30");
        assert!(
            within(5, || shared.running(busy.id()).as_deref() == Some("sleep")),
            "{:?}",
            shared.running(busy.id())
        );
    }

    /// The adopted link's cached winsize is the pty's, not the dump's: the
    /// dump dimensions belong to the replay surface only.
    #[test]
    fn adopting_does_not_resize_the_pty_to_the_dump_dimensions() {
        let mut model = model::init();
        let desc = SurfaceDesc {
            shell: Some("/bin/sh".to_owned()),
            args: vec!["-c".to_owned(), "sleep 5".to_owned()],
            cols: 60,
            rows: 30,
            ..SurfaceDesc::default()
        };
        let scratch = Arc::new(model.engine.create_surface(&desc).expect("scratch surface"));
        let mut link =
            crate::link::PtyLink::spawn(Arc::clone(&scratch), &desc, Arc::clone(&model.shared))
                .expect("spawn the shell");
        link.stop_reader();
        let (master, shell) = link.hand_over().expect("hand the master over");
        let pty = (60, 30, 840, 900);
        crate::link::set_winsize(master.as_raw_fd(), pty);
        let probe = unsafe { std::fs::File::from_raw_fd(libc::dup(master.as_raw_fd())) };
        let adopted = crate::handover::Adopted {
            fd: master,
            shell,
            profile: None,
            title: String::new(),
            status: None,
            mode: 0,
            active: false,
            index: 0,
            window: 0,
            leaf: 0,
            tree: String::new(),
            scrollback: b"prompt> ".to_vec(),
            offset: 0,
            winsize: pty,
            grid: (100, 30),
            blob: Vec::new(),
            ack: None,
        };
        open_adopted(&mut model, PANE_MARK, adopted);
        assert!(
            within(3, || crate::link::winsize_of(probe.as_raw_fd()) == pty),
            "the adopt moved the pty off its own winsize: {:?}",
            crate::link::winsize_of(probe.as_raw_fd())
        );
    }

    #[test]
    fn an_open_url_sequence_is_decoded() {
        let encoded = base64::engine::general_purpose::STANDARD.encode("https://example.com/a?b=c");
        let bytes = format!("\x1b]1337;OpenURL=:{encoded}\x07");
        let (_, url) = open_url_request(bytes.as_bytes()).expect("open url");
        assert_eq!(url, "https://example.com/a?b=c");
    }

    #[test]
    fn closing_the_pane_ends_its_reader_while_the_shell_runs() {
        let (shared, _engine, surface) =
            shell(r#"set -m; (trap '' HUP; exec sleep 10) & sleep 30"#);
        shared.forget(surface.id());
        // The reader holds the other reference to the surface until it ends.
        assert!(
            within(5, || Arc::strong_count(&surface) == 1),
            "the reader outlived its pane"
        );
    }
}
