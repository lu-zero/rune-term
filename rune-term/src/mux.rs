//! A tmux session in control mode as a tab group: a window is a tab and a pane
//! is a leaf. tmux owns the layout. rune-term reports its size in cells and
//! mirrors the layout tmux sends back. rmux speaks the same protocol, and
//! either can run on an ssh host.

mod agent;
mod remote;
mod target;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{self, BufRead, Read, Write};
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use rune::{PopupItem, PopupMenu, Tx};
use term_mux::tmux::{self, Update, Window};
use term_mux::Layout;
use term_vt::{Surface, SurfaceDesc, SurfaceId};

use crate::chrome::{Leaf, LeafId, Node, Tab, TabGroup, TabGroupId};
use crate::closing::Close;
use crate::delegate::{self, Shared};
use crate::model::Model;
use crate::split::Axis;
pub(crate) use target::{Program, Target};

/// What the command line asked to open once the window is up.
enum Queued {
    Session(Target, Via, Vec<String>),
    Profile(String),
}

static QUEUED: Mutex<Option<Queued>> = Mutex::new(None);
/// Above any group a test or the strip made by hand.
static NEXT_GROUP: AtomicU32 = AtomicU32::new(1 << 16);

/// Output kept for a pane that has no surface yet. Past this it is dropped:
/// showing a hidden window redraws it from a capture.
const EARLY_CAP: usize = 1 << 20;

/// How a group reaches its multiplexer: a child's pipes, ssh's among them, or
/// the agent's roaming link.
#[derive(Clone)]
pub(crate) enum Via {
    Pipes,
    Agent(agent::Shared),
}

impl Via {
    pub fn of(transport: crate::settings::Transport) -> Self {
        match transport {
            crate::settings::Transport::Ssh => Via::Pipes,
            crate::settings::Transport::Agent => Via::Agent(agent::Shared::default()),
        }
    }
}

pub(crate) struct Mux {
    pub group: TabGroupId,
    target: Target,
    via: Via,
    /// Reconnections tried since the link was last lost; each waits longer.
    retries: u32,
    /// The session's name once the multiplexer reports it.
    session: Option<String>,
    /// The profile its tabs take.
    profile: String,
    input: mpsc::Sender<Vec<u8>>,
    panes: Arc<Mutex<Panes>>,
    windows: Vec<Window>,
    /// A session reattached at startup must not take focus on its first listing.
    restored: bool,
    /// Input modes saved at the last exit, replayed into each pane's fresh
    /// surface on the first listing after a reattach.
    saved_modes: HashMap<u32, (u32, u8)>,
    /// The surface of each pane in a shown window.
    surfaces: HashMap<u32, SurfaceId>,
    hidden: BTreeSet<u32>,
    /// The cells a split tab fills. A lone pane's surface has its own size.
    slot: Option<(u16, u16)>,
    reported: Option<(u16, u16)>,
    selected: Option<(u32, u32)>,
    /// The last `resize-pane` sent, so a drag does not repeat it on every move.
    resized: Option<(u32, Axis, u16)>,
    /// Each window's layout as the user left it, which a window resize scales.
    basis: HashMap<u32, Layout>,
    /// The scaled layout sent to each window and not reported back yet.
    sent: HashMap<u32, Layout>,
}

impl Drop for Mux {
    fn drop(&mut self) {
        let _ = self.input.send(b"detach-client\n".to_vec());
    }
}

/// The reader injects output here, in tmux's order, so a capture and the
/// output after it reach the surface in the order tmux wrote them.
#[derive(Default)]
struct Panes {
    live: HashMap<u32, Arc<Surface>>,
    early: HashMap<u32, Vec<u8>>,
    /// Each live surface's size, which only tmux's layouts change.
    sizes: HashMap<u32, (u16, u16)>,
    cell_px: (u16, u16),
}

/// The session `setup` attaches.
pub(crate) fn queue(target: Target, via: Via, session: Session) {
    *QUEUED.lock().expect("tmux") = Some(Queued::Session(target, via, session_args(session)));
}

#[cfg(feature = "pty")]
/// State to persist for a restart: one entry per attached session.
pub(crate) fn snapshot(model: &Model) -> Vec<crate::session_state::SavedSession> {
    model
        .muxes
        .iter()
        .filter_map(|mux| {
            let session = mux.session.clone()?;
            let index = model
                .tabs
                .iter()
                .position(|tab| tab.group == Some(mux.group))
                .unwrap_or(usize::MAX);
            let transport = match &mux.via {
                Via::Pipes => "ssh",
                Via::Agent(_) => "agent",
            };
            let panes = mux.panes.lock().expect("panes");
            let modes = mux
                .surfaces
                .keys()
                .filter_map(|pane| {
                    panes.live.get(pane).map(|surface| {
                        let (mode, kitty) = surface.input_modes();
                        crate::session_state::SavedPaneModes {
                            pane: *pane,
                            mode,
                            kitty,
                        }
                    })
                })
                .collect();
            drop(panes);
            Some(crate::session_state::SavedSession {
                program: mux.target.program.name().to_owned(),
                host: mux.target.host.clone(),
                socket: mux.target.socket.clone(),
                session: Some(session),
                transport: transport.to_owned(),
                index,
                modes,
            })
        })
        .collect()
}

#[cfg(feature = "pty")]
/// Attach the sessions the previous instance had open. One that fails stays
/// saved, so a later launch can retry it.
pub(crate) fn restore_saved(model: &mut Model) {
    let mut failed = Vec::new();
    for saved in crate::session_state::take() {
        let Some(program) = Program::from_name(&saved.program) else {
            continue;
        };
        let Some(session) = saved.session.clone() else {
            continue;
        };
        let target = Target {
            program,
            host: saved.host.clone(),
            socket: saved.socket.clone(),
        };
        let via = match saved.transport.as_str() {
            "agent" => Via::Agent(agent::Shared::default()),
            _ => Via::Pipes,
        };
        match attach_via(
            model,
            &target,
            via,
            &session_args(Session::Attach(&session)),
        ) {
            Ok(group) => {
                if let Some(mux) = model.muxes.iter_mut().find(|mux| mux.group == group) {
                    mux.restored = true;
                    mux.saved_modes = saved
                        .modes
                        .iter()
                        .map(|pane| (pane.pane, (pane.mode, pane.kitty)))
                        .collect();
                }
            }
            Err(err) => {
                let title = format!(
                    "Could not reattach {} session {session}",
                    target.program.name()
                );
                notify(model, title, err.to_string());
                failed.push(saved);
            }
        }
    }
    if !failed.is_empty() {
        crate::session_state::save(&failed);
    }
}

/// The profile `setup` opens: a session one attaches, any other is the first tab's.
pub(crate) fn queue_profile(name: String) {
    *QUEUED.lock().expect("tmux") = Some(Queued::Profile(name));
}

/// Before the first tab's shell starts: a queued profile that is not a session
/// becomes that tab's profile.
pub(crate) fn start_queued_profile(model: &mut Model) {
    let mut queued = QUEUED.lock().expect("tmux");
    let Some(Queued::Profile(name)) = &*queued else {
        return;
    };
    let Some(profile) = model.config.profile(name) else {
        eprintln!("rune-term: no profile named '{name}'");
        *queued = None;
        return;
    };
    if Program::from_name(profile.backend.trim()).is_some() {
        return;
    }
    if let Some(tab) = model.tabs.get_mut(model.active) {
        tab.profile = name.clone();
    }
    *queued = None;
    drop(queued);
    crate::tabs::apply_active_profile(model);
}

/// Logged, and shown in the window until closed.
fn notify(model: &mut Model, title: String, detail: String) {
    eprintln!("rune-term: {title}: {detail}");
    model.notices.push(crate::chrome::Notice {
        title,
        detail,
        source: None,
    });
}

pub(crate) fn attach_queued(model: &mut Model) {
    match QUEUED.lock().expect("tmux").take() {
        Some(Queued::Session(target, via, args)) => {
            if let Err(err) = attach_via(model, &target, via, &args) {
                let title = format!("Could not start {}", target.program.name());
                notify(model, title, err.to_string());
            }
        }
        Some(Queued::Profile(name)) => {
            open_profile(model, &name);
        }
        None => {}
    }
}

/// The sessions on the target's server. None when the program is not installed,
/// and empty when no server runs. It runs on the UI thread, so only for a local target.
pub(crate) fn sessions(target: &Target) -> Option<Vec<String>> {
    let out = target
        .command(&["list-sessions", "-F", "#{session_name}"].map(String::from))
        .stderr(Stdio::null())
        .output()
        .ok()?;
    Some(
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::to_owned)
            .collect(),
    )
}

/// `rune-term sessions`. A program missing here, or on the host, is skipped.
/// 1 when ssh could not reach the host.
pub(crate) fn print_sessions(host: Option<String>, server: Option<String>) -> i32 {
    for program in [Program::Tmux, Program::Rmux] {
        let target = Target {
            program,
            host: host.clone(),
            socket: server.clone(),
        };
        match remote::list(&target) {
            remote::Listed::Sessions(sessions) => {
                for session in sessions {
                    println!("{}\t{session}", program.name());
                }
            }
            remote::Listed::Unreachable(said) if host.is_some() => {
                eprintln!("rune-term: {said}");
                return 1;
            }
            _ => {}
        }
    }
    0
}

/// What a name prompt names: a session to start, a host to start one on, or a
/// profile that reopens a group.
pub(crate) enum Naming {
    Session(Target),
    Host(Program),
    Profile(TabGroupId),
}

pub(crate) struct NamePrompt {
    pub naming: Naming,
    pub edit: rune::TextEdit,
    /// Why the last name was refused.
    pub error: Option<String>,
}

impl NamePrompt {
    fn new(naming: Naming, text: &str) -> Self {
        let mut edit = rune::TextEdit::new(text);
        edit.focused = true;
        Self {
            naming,
            edit,
            error: None,
        }
    }
}

pub(crate) enum Session<'a> {
    /// tmux picks the name.
    New,
    /// Attaches the session instead when one has this name.
    Named(&'a str),
    Attach(&'a str),
}

fn session_args(session: Session) -> Vec<String> {
    let args = match session {
        Session::New => vec!["new-session".to_owned()],
        Session::Named(name) => ["new-session", "-A", "-s", name].map(String::from).to_vec(),
        // `=` matches the name exactly, not as a prefix.
        Session::Attach(name) => vec!["attach-session".into(), "-t".into(), format!("={name}")],
    };
    [vec!["-C".to_owned()], args].concat()
}

/// Where a profile whose backend is tmux or rmux runs, and the session it names.
fn profile_target(profile: &crate::settings::Profile) -> Option<(Target, Option<String>)> {
    let program = Program::from_name(profile.backend.trim())?;
    let non_empty = |field: &Option<String>| {
        field
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let target = Target {
        program,
        host: non_empty(&profile.host),
        socket: non_empty(&profile.server),
    };
    Some((target, non_empty(&profile.session)))
}

/// A profile whose backend is tmux or rmux: its session, here or on its host.
/// False for any other backend.
pub(crate) fn open_profile(model: &mut Model, name: &str) -> bool {
    let Some(profile) = model.config.profile(name) else {
        return false;
    };
    let via = Via::of(profile.transport);
    let Some((target, session)) = profile_target(profile) else {
        return false;
    };
    let session = match &session {
        Some(session) => Session::Named(session),
        None => Session::New,
    };
    match attach_via(model, &target, via, &session_args(session)) {
        Ok(group) => {
            if let Some(mux) = model.muxes.iter_mut().find(|mux| mux.group == group) {
                mux.profile = name.to_owned();
            }
        }
        Err(err) => {
            let title = format!("Could not start {}", target.program.name());
            notify(model, title, err.to_string());
        }
    }
    true
}

/// From the menu. The session's windows arrive as tabs once tmux lists them.
pub(crate) fn open_session(model: &mut Model, target: &Target, session: Session) {
    if let Err(err) = attach(model, target, &session_args(session)) {
        let title = format!("Could not start {}", target.program.name());
        notify(model, title, err.to_string());
    }
}

pub(crate) fn ask_name(model: &mut Model, target: Target) {
    model.name_prompt = Some(NamePrompt::new(Naming::Session(target), ""));
}

/// The prompt to save the tab's group as a profile, named for its session.
pub(crate) fn ask_profile_name(model: &mut Model, index: usize) {
    let Some((mux, _)) = window_of(model, index) else {
        return;
    };
    let mux = &model.muxes[mux];
    let name = mux
        .target
        .label(mux.session.as_deref().unwrap_or(mux.target.program.name()));
    model.name_prompt = Some(NamePrompt::new(Naming::Profile(mux.group), &name));
}

/// The name the prompt holds. An empty session name starts nothing; a refused
/// profile name keeps the prompt open with the reason.
pub(crate) fn submit_name(model: &mut Model) {
    let Some(prompt) = model.name_prompt.take() else {
        return;
    };
    let name = prompt.edit.text.trim().to_owned();
    match &prompt.naming {
        Naming::Session(target) => {
            if !name.is_empty() {
                open_session(model, target, Session::Named(&name));
            }
        }
        Naming::Host(program) => {
            if name.is_empty() {
                return;
            }
            if name.contains(char::is_whitespace) {
                model.name_prompt = Some(NamePrompt {
                    error: Some(format!("'{name}' cannot name a host")),
                    ..prompt
                });
                return;
            }
            let target = Target {
                program: *program,
                host: Some(name),
                socket: None,
            };
            if !model.hosts.contains(&target) {
                model.hosts.push(target.clone());
            }
            open_session(model, &target, Session::New);
        }
        Naming::Profile(group) => {
            if let Err(err) = save_profile(model, *group, &name) {
                model.name_prompt = Some(NamePrompt {
                    error: Some(err),
                    ..prompt
                });
            }
        }
    }
}

/// A profile that attaches the group's session again, here or on its host, with
/// the font and theme its tabs have.
fn save_profile(model: &mut Model, group: TabGroupId, name: &str) -> Result<(), String> {
    if !crate::settings::name_ok(name) {
        return Err(format!("'{name}' cannot name a profile"));
    }
    if model.config.profile(name).is_some() {
        return Err(format!("A profile named '{name}' exists"));
    }
    let Some(mux) = model.muxes.iter().find(|mux| mux.group == group) else {
        return Err("The session is gone".to_owned());
    };
    let mut profile = model
        .config
        .profile(&mux.profile)
        .cloned()
        .unwrap_or_default();
    profile.backend = mux.target.program.name().to_owned();
    profile.host = mux.target.host.clone();
    profile.server = mux.target.socket.clone();
    profile.transport = match mux.via {
        Via::Pipes => crate::settings::Transport::Ssh,
        Via::Agent(_) => crate::settings::Transport::Agent,
    };
    profile.session = mux.session.clone();
    profile.shell = None;
    profile.cwd = None;
    model
        .config
        .profiles
        .insert(name.to_owned(), profile.clone());
    if let Err(err) = model.config.save() {
        model.config.profiles.remove(name);
        return Err(format!("Could not save: {err}"));
    }
    if let Some(settings) = &model.settings {
        let name = name.to_owned();
        settings.update(move |settings, _tx| {
            crate::settings_ui::profiles::add(settings, name, profile)
        });
    }
    Ok(())
}

/// `args` follow the program and its socket, and include `-C`.
pub(crate) fn attach(
    model: &mut Model,
    target: &Target,
    args: &[String],
) -> io::Result<TabGroupId> {
    attach_via(model, target, Via::Pipes, args)
}

fn attach_via(
    model: &mut Model,
    target: &Target,
    via: Via,
    args: &[String],
) -> io::Result<TabGroupId> {
    let group = TabGroupId(NEXT_GROUP.fetch_add(1, Ordering::Relaxed));
    let panes = Arc::new(Mutex::new(Panes::default()));
    let input = link(
        &model.shared,
        target,
        &via,
        args,
        group,
        &panes,
        Duration::ZERO,
    )?;
    if matches!(target.program, Program::Tmux | Program::Rmux) {
        let _ = input.send(b"set-option -g allow-passthrough on\n".to_vec());
        let helper = crate::settings::BROWSER_HELPER;
        let _ = input.send(format!("set-environment -g BROWSER {helper}\n").into_bytes());
    }
    model.tab_groups.push(TabGroup {
        id: group,
        label: target.label(target.program.name()),
        collapsed: false,
        lost: false,
    });
    model.muxes.push(Mux {
        group,
        target: target.clone(),
        via,
        retries: 0,
        session: None,
        profile: model.config.default_profile_name().to_owned(),
        input,
        panes,
        windows: Vec::new(),
        restored: false,
        saved_modes: HashMap::new(),
        surfaces: HashMap::new(),
        hidden: BTreeSet::new(),
        slot: None,
        reported: None,
        selected: None,
        resized: None,
        basis: HashMap::new(),
        sent: HashMap::new(),
    });
    Ok(group)
}

/// The multiplexer, with a thread writing what the group sends it and one
/// reading what it says back into the group's panes.
///
/// The agent's link connects on a thread of its own, after `delay`, so a
/// reconnection waits out its backoff without holding the window.
fn link(
    shared: &Arc<Shared>,
    target: &Target,
    via: &Via,
    args: &[String],
    group: TabGroupId,
    panes: &Arc<Mutex<Panes>>,
    delay: Duration,
) -> io::Result<mpsc::Sender<Vec<u8>>> {
    let (input, queued) = mpsc::channel::<Vec<u8>>();
    let reader = (Arc::clone(panes), Arc::clone(shared), input.clone());
    let roam = match via {
        Via::Pipes => None,
        Via::Agent(roam) => Some(Arc::clone(roam)),
    };
    let Some(roam) = roam else {
        let mut child = target
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let complaint = thread::Builder::new()
            .name(format!("tmux-stderr-{}", group.0))
            .spawn(move || last_line(stderr))?;
        write(stdin, queued, group)?;
        thread::Builder::new()
            .name(format!("tmux-read-{}", group.0))
            .spawn(move || {
                let (panes, shared, input) = reader;
                match read(stdout, &panes, &shared, &input, group) {
                    Ok(reason) => {
                        shared.push_mux(group, Update::Exit(reason));
                        let _ = child.wait();
                    }
                    Err(err) => {
                        let status = child.wait();
                        let status =
                            status.map_or_else(|err| err.to_string(), |status| status.to_string());
                        let complaint = complaint.join().ok().flatten();
                        shared.push_mux_lost(group, complaint.or(err).unwrap_or(status));
                    }
                }
            })?;
        return Ok(input);
    };
    let (target, args) = (target.clone(), args.to_vec());
    let link = agent::supersede(&roam);
    thread::Builder::new()
        .name(format!("tmux-roam-{}", group.0))
        .spawn(move || {
            thread::sleep(delay);
            let (panes, shared, input) = reader;
            if !agent::current(&roam, link) {
                return;
            }
            let client = match agent::connect(&target, &roam, &args) {
                Ok(client) => client,
                Err(_) if !agent::current(&roam, link) => return,
                Err(why) => return shared.push_mux_lost(group, why),
            };
            if !agent::current(&roam, link) {
                return;
            }
            let term_roam::Client { reader, writer, .. } = client;
            if write(writer, queued, group).is_err() {
                return shared.push_mux_lost(group, "no thread for the link".to_owned());
            }
            match read(reader, &panes, &shared, &input, group) {
                Ok(reason) => shared.push_mux(group, Update::Exit(reason)),
                Err(err) => shared.push_mux_lost(
                    group,
                    err.unwrap_or_else(|| "the agent closed the link".to_owned()),
                ),
            }
        })?;
    Ok(input)
}

/// Input for the multiplexer, in the order it was queued.
fn write(
    mut to: impl Write + Send + 'static,
    queued: mpsc::Receiver<Vec<u8>>,
    group: TabGroupId,
) -> io::Result<()> {
    thread::Builder::new()
        .name(format!("tmux-write-{}", group.0))
        .spawn(move || {
            for bytes in queued {
                if to.write_all(&bytes).is_err() {
                    break;
                }
            }
        })?;
    Ok(())
}

/// What ssh or the multiplexer said last on stderr: why it stopped, when it did.
fn last_line(stderr: impl Read) -> Option<String> {
    io::BufReader::new(stderr)
        .lines()
        .map_while(Result::ok)
        .map(|line| line.trim().to_owned())
        .filter(|line| !line.is_empty())
        .last()
}

/// The `%exit` reason, or, when the link ended without one, the read error if any.
fn read(
    mut stdout: impl Read,
    panes: &Mutex<Panes>,
    shared: &Shared,
    input: &mpsc::Sender<Vec<u8>>,
    group: TabGroupId,
) -> Result<Option<String>, Option<String>> {
    let mut client = tmux::Client::default();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = match stdout.read(&mut buf) {
            Ok(0) => return Err(None),
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(Some(err.to_string())),
        };
        for update in client.feed(&buf[..n]) {
            match update {
                Update::Output { pane, bytes } => deliver(panes, shared, pane, &bytes),
                Update::Windows(windows) => {
                    follow_sizes(panes, shared, &windows);
                    shared.push_mux(group, Update::Windows(windows));
                }
                Update::Exit(reason) => return Ok(reason),
                other => shared.push_mux(group, other),
            }
        }
        let commands = client.take_commands();
        if !commands.is_empty() {
            let _ = input.send(commands.into_bytes());
        }
    }
}

/// Injected under the lock, so a surface the UI is making cannot get its
/// early output after later output.
fn deliver(panes: &Mutex<Panes>, shared: &Shared, pane: u32, bytes: &[u8]) {
    #[cfg(feature = "pty")]
    if let Some((_, url)) = crate::delegate::open_url_request(bytes) {
        shared.push(crate::delegate::HostEvent::OpenUrl { url });
    }
    let mut panes = panes.lock().expect("panes");
    if let Some(surface) = panes.live.get(&pane) {
        #[cfg(feature = "pty")]
        {
            if crate::delegate::asks_for_upload(bytes) {
                shared.push(crate::delegate::HostEvent::RequestUpload {
                    surface: surface.id(),
                });
            }
        }
        surface.inject_output(bytes);
        shared.raise(surface.id());
        return;
    }
    let early = panes.early.entry(pane).or_default();
    if early.len() + bytes.len() > EARLY_CAP {
        early.clear();
    }
    early.extend_from_slice(bytes);
}

/// A pane takes tmux's size here, between the output before the layout and
/// the output after it, as tmux applied them.
fn follow_sizes(panes: &Mutex<Panes>, shared: &Shared, windows: &[Window]) {
    let mut panes = panes.lock().expect("panes");
    let (cell_w, cell_h) = panes.cell_px;
    for (pane, (cols, rows)) in windows
        .iter()
        .flat_map(|window| tmux::sizes(&window.layout))
    {
        let Some(surface) = panes.live.get(&pane).cloned() else {
            continue;
        };
        if panes.sizes.insert(pane, (cols, rows)) != Some((cols, rows)) {
            surface.resize(
                cols,
                rows,
                cols.saturating_mul(cell_w),
                rows.saturating_mul(cell_h),
            );
            shared.raise(surface.id());
        }
    }
}

/// Whether tmux sizes this surface. The layout must not resize it.
pub(crate) fn owns(model: &Model, surface: SurfaceId) -> bool {
    model
        .muxes
        .iter()
        .any(|mux| mux.surfaces.values().any(|id| *id == surface))
}

pub(crate) fn apply(model: &mut Model, group: TabGroupId, update: Update, tx: &mut Tx) -> bool {
    let Some(index) = model.muxes.iter().position(|mux| mux.group == group) else {
        return false;
    };
    if model.muxes[index].retries > 0 {
        model.muxes[index].retries = 0;
        if let Some(entry) = model.tab_groups.iter_mut().find(|entry| entry.id == group) {
            entry.lost = false;
        }
    }
    match update {
        Update::Output { .. } => false,
        Update::Session(name) => {
            let label = model.muxes[index].target.label(&name);
            model.muxes[index].session = Some(name);
            if let Some(entry) = model.tab_groups.iter_mut().find(|g| g.id == group) {
                entry.label = label;
            }
            true
        }
        Update::Windows(windows) => {
            follow(model, index, windows, tx);
            true
        }
        Update::Exit(reason) => {
            if let Some(reason) = reason {
                let title = model.muxes[index].target.program.name().to_owned();
                notify(model, title, reason);
            }
            end(model, index, tx);
            true
        }
    }
}

/// A window's layout is the basis scaled to its size, the multiplexer's even
/// resize before the scaled layout sent with that size lands, or the user's
/// change: a split or a dragged divider, which is the new basis.
fn keep_basis(mux: &mut Mux, windows: &[Window]) {
    mux.basis
        .retain(|id, _| windows.iter().any(|window| window.id == *id));
    for window in windows {
        let (cols, rows) = window.layout.size();
        if let Some(basis) = mux.basis.get(&window.id) {
            if basis.scaled(cols, rows) == window.layout {
                if mux.sent.get(&window.id) == Some(&window.layout) {
                    mux.sent.remove(&window.id);
                }
                continue;
            }
        }
        if let Some(sent) = mux.sent.remove(&window.id) {
            if tmux::panes(&sent) == tmux::panes(&window.layout) {
                mux.sent.insert(window.id, sent);
                continue;
            }
        }
        mux.basis.insert(window.id, window.layout.clone());
    }
}

/// Mirror the windows. While the strip is on this session, or on its first
/// listing, the selected tab follows tmux's current window.
fn follow(model: &mut Model, index: usize, windows: Vec<Window>, tx: &mut Tx) {
    let group = model.muxes[index].group;
    let was = current(&model.muxes[index].windows);
    let first = model.muxes[index].windows.is_empty() && !model.muxes[index].restored;
    let on_group = model
        .tabs
        .get(model.active)
        .is_some_and(|tab| tab.group == Some(group));
    let mux = &mut model.muxes[index];
    mux.hidden
        .retain(|id| windows.iter().any(|window| window.id == *id));
    keep_basis(mux, &windows);
    mux.windows = windows;
    let now = current(&mux.windows);
    mux.selected = now;
    sync_tabs(model, index);
    if model.tabs.is_empty() {
        tx.close_window();
        return;
    }
    if (first || on_group) && now != was {
        if let Some(at) = now.and_then(|(window, _)| tab_of(model, group, window)) {
            model.active = at;
        }
    }
    crate::tabs::show_active(model);
    if model.tabs[model.active].group == Some(group) {
        crate::tabs::focus_active(model, tx);
    }
}

fn current(windows: &[Window]) -> Option<(u32, u32)> {
    windows
        .iter()
        .find(|window| window.active)
        .map(|window| (window.id, window.active_pane))
}

fn tab_of(model: &Model, group: TabGroupId, window: u32) -> Option<usize> {
    model
        .tabs
        .iter()
        .position(|tab| tab.group == Some(group) && tab.window == Some(window))
}

/// One tab per shown window, each tree rebuilt from tmux's layout. The
/// selected tab stays selected when tabs before it come or go.
fn sync_tabs(model: &mut Model, index: usize) {
    let group = model.muxes[index].group;
    let active_surface = model
        .tabs
        .get(model.active)
        .and_then(crate::tabs::surface_of);
    let selected = model.tabs.get(model.active).map(|tab| {
        (
            tab.group,
            tab.window,
            crate::tabs::surfaces_of(&tab.root).first().copied(),
        )
    });
    let mux = &model.muxes[index];
    let shown: Vec<Window> = mux
        .windows
        .iter()
        .filter(|window| !mux.hidden.contains(&window.id))
        .cloned()
        .collect();
    model.tabs.retain(|tab| {
        tab.group != Some(group) || shown.iter().any(|window| Some(window.id) == tab.window)
    });
    let wanted: HashSet<u32> = shown
        .iter()
        .flat_map(|window| tmux::panes(&window.layout))
        .collect();
    let stale: Vec<(u32, SurfaceId)> = model.muxes[index]
        .surfaces
        .iter()
        .filter(|(pane, _)| !wanted.contains(pane))
        .map(|(pane, id)| (*pane, *id))
        .collect();
    for (pane, id) in stale {
        release(model, index, pane, id);
    }
    let mut leaves = HashMap::new();
    for tab in model.tabs.iter().filter(|tab| tab.group == Some(group)) {
        crate::tabs::walk(&tab.root, &mut |leaf| {
            leaves.insert(leaf.surface, leaf.id);
        });
    }
    let (mut next_leaf, _) = crate::tabs::next_ids(model);
    let mut next_mark = model
        .terminal
        .iter_mut()
        .map(|host| host.mark)
        .max()
        .unwrap_or(0)
        + 1;
    let mut ids = Ids {
        leaves: &leaves,
        next_leaf: &mut next_leaf,
        next_mark: &mut next_mark,
    };
    for window in &shown {
        let root = build(model, index, &window.layout, &mut ids);
        let focused = model.muxes[index]
            .surfaces
            .get(&window.active_pane)
            .and_then(|surface| leaf_of(&root, *surface))
            .unwrap_or_else(|| crate::split::first_leaf(&root));
        match tab_of(model, group, window.id) {
            Some(at) => {
                let tab = &mut model.tabs[at];
                if tab.window != Some(window.id) {
                    // A different tmux window is a different shell's status.
                    tab.status = None;
                }
                tab.window = Some(window.id);
                tab.root = root;
                tab.title = window.name.clone();
                tab.focused = focused;
            }
            None => {
                let at = model
                    .tabs
                    .iter()
                    .rposition(|tab| tab.group == Some(group))
                    .map_or(model.tabs.len(), |last| last + 1);
                let profile = model.muxes[index].profile.clone();
                model.tabs.insert(
                    at,
                    Tab {
                        title: window.name.clone(),
                        profile,
                        root,
                        focused,
                        group: Some(group),
                        window: Some(window.id),
                        fit: None,
                        status: None,
                        mru: None,
                    },
                );
            }
        }
    }
    let found = selected.and_then(|(group, window, surface)| {
        model.tabs.iter().position(|tab| match window {
            Some(_) => tab.group == group && tab.window == window,
            None => crate::tabs::surfaces_of(&tab.root).first().copied() == surface,
        })
    });
    model.active = found
        .or_else(|| active_surface.and_then(|surface| crate::tabs::tab_of_surface(model, surface)))
        .unwrap_or(model.active.min(model.tabs.len().saturating_sub(1)));
}

struct Ids<'a> {
    leaves: &'a HashMap<SurfaceId, LeafId>,
    next_leaf: &'a mut u32,
    next_mark: &'a mut u32,
}

/// tmux's splits hold any number of children. The split tree's hold two, so
/// later children nest to the right, one divider each.
fn build(model: &mut Model, index: usize, layout: &Layout, ids: &mut Ids) -> Node {
    match layout {
        Layout::Pane { id, cols, rows } => {
            let surface = match model.muxes[index].surfaces.get(id) {
                Some(surface) => *surface,
                None => {
                    let mark = *ids.next_mark;
                    *ids.next_mark += 1;
                    open_pane(model, index, *id, mark, *cols, *rows)
                }
            };
            let mark = model
                .terminal
                .get(surface)
                .map(|host| host.mark)
                .expect("a live pane has a host");
            let leaf = ids.leaves.get(&surface).copied().unwrap_or_else(|| {
                let leaf = LeafId(*ids.next_leaf);
                *ids.next_leaf += 1;
                leaf
            });
            Node::Leaf(Leaf {
                id: leaf,
                surface,
                mark,
                cols: *cols,
                rows: *rows,
            })
        }
        Layout::Split { axis, children, .. } => {
            let axis = match axis {
                term_mux::Axis::Horizontal => Axis::Horizontal,
                term_mux::Axis::Vertical => Axis::Vertical,
            };
            let nodes: Vec<Node> = children
                .iter()
                .map(|child| build(model, index, child, ids))
                .collect();
            nodes
                .into_iter()
                .rev()
                .reduce(|right, left| Node::Split {
                    axis,
                    left: Box::new(left),
                    right: Box::new(right),
                })
                .expect("a split has children")
        }
    }
}

fn leaf_of(node: &Node, surface: SurfaceId) -> Option<LeafId> {
    match node {
        Node::Leaf(leaf) => (leaf.surface == surface).then_some(leaf.id),
        Node::Split { left, right, .. } => {
            leaf_of(left, surface).or_else(|| leaf_of(right, surface))
        }
    }
}

fn open_pane(
    model: &mut Model,
    index: usize,
    pane: u32,
    mark: u32,
    cols: u16,
    rows: u16,
) -> SurfaceId {
    let desc = SurfaceDesc {
        cols,
        rows,
        ..SurfaceDesc::default()
    };
    let surface = delegate::open_bare(model, mark, cols, rows, &desc);
    let id = surface.id();
    let mux = &mut model.muxes[index];
    // A reattach does not replay the pane's mode-setting escapes, so the modes
    // saved at the last exit stand in for them until the pane emits again.
    let saved = if mux.restored {
        mux.saved_modes.remove(&pane)
    } else {
        None
    };
    model.shared.route_to_mux(id, mux.input.clone(), pane);
    let mut panes = mux.panes.lock().expect("panes");
    if let Some(early) = panes.early.remove(&pane) {
        surface.inject_output(&early);
        model.shared.raise(id);
    }
    if let Some((mode, kitty)) = saved {
        surface.restore_input_modes(mode, kitty);
    }
    panes.live.insert(pane, surface);
    panes.sizes.insert(pane, (cols, rows));
    drop(panes);
    mux.surfaces.insert(pane, id);
    id
}

fn release(model: &mut Model, index: usize, pane: u32, id: SurfaceId) {
    let mux = &mut model.muxes[index];
    {
        let mut held = mux.panes.lock().expect("panes");
        held.live.remove(&pane);
        held.sizes.remove(&pane);
    }
    mux.surfaces.remove(&pane);
    model.shared.forget(id);
    model.terminal.remove(id);
}

/// The link dropped. A group that never reached its session goes; one that
/// did stays, greyed, for its tab menu to reconnect.
pub(crate) fn lost(model: &mut Model, group: TabGroupId, reason: &str, tx: &mut Tx) -> bool {
    let Some(index) = model.muxes.iter().position(|mux| mux.group == group) else {
        return false;
    };
    let mux = &model.muxes[index];
    let title = match &mux.session {
        Some(session) => format!(
            "Lost {} session {}",
            mux.target.program.name(),
            mux.target.label(session)
        ),
        None => format!(
            "Could not open {}",
            mux.target.label(mux.target.program.name())
        ),
    };
    let reached = mux.session.is_some();
    let roams = matches!(mux.via, Via::Agent(_));
    let retries = mux.retries;
    if retries == 0 {
        notify(model, title, reason.to_owned());
    }
    if !reached {
        end(model, index, tx);
        return true;
    }
    if let Some(entry) = model.tab_groups.iter_mut().find(|entry| entry.id == group) {
        entry.lost = true;
    }
    if roams {
        model.muxes[index].retries += 1;
        relink(model, index, Duration::from_secs(1 << retries.min(5)));
    }
    true
}

/// A lost group attaches its session again, over a new link, into the tabs it has.
/// tmux redraws every pane on attach. A session gone in the meantime starts anew.
pub(crate) fn reconnect(model: &mut Model, index: usize) {
    let Some((at, _)) = window_of(model, index) else {
        return;
    };
    if relink(model, at, Duration::ZERO) {
        let group = model.muxes[at].group;
        if let Some(entry) = model.tab_groups.iter_mut().find(|entry| entry.id == group) {
            entry.lost = false;
        }
    }
}

/// A new link for the group's session, after `delay`. False when none could start.
fn relink(model: &mut Model, at: usize, delay: Duration) -> bool {
    let mux = &model.muxes[at];
    let Some(session) = mux.session.clone() else {
        return false;
    };
    let args = session_args(Session::Named(&session));
    let linked = link(
        &model.shared,
        &mux.target,
        &mux.via,
        &args,
        mux.group,
        &mux.panes,
        delay,
    );
    let input = match linked {
        Ok(input) => input,
        Err(err) => {
            let title = format!("Could not reconnect {}", mux.target.program.name());
            notify(model, title, err.to_string());
            return false;
        }
    };
    let mux = &model.muxes[at];
    for (pane, id) in &mux.surfaces {
        model.shared.route_to_mux(*id, input.clone(), *pane);
    }
    let mux = &mut model.muxes[at];
    mux.input = input;
    mux.reported = None;
    mux.selected = None;
    mux.resized = None;
    true
}

/// tmux went away. Its tabs go with it.
fn end(model: &mut Model, index: usize, tx: &mut Tx) {
    let mux = model.muxes.remove(index);
    let group = mux.group;
    for id in mux.surfaces.values() {
        model.shared.forget(*id);
        model.terminal.remove(*id);
    }
    let selected = model
        .tabs
        .get(model.active)
        .map(|tab| crate::tabs::surfaces_of(&tab.root));
    model.tabs.retain(|tab| tab.group != Some(group));
    model.tab_groups.retain(|entry| entry.id != group);
    if model.tabs.is_empty() {
        model.active = 0;
        tx.close_window();
        return;
    }
    model.active = selected
        .and_then(|surfaces| {
            model
                .tabs
                .iter()
                .position(|tab| crate::tabs::surfaces_of(&tab.root) == surfaces)
        })
        .unwrap_or(model.active.min(model.tabs.len() - 1));
    crate::tabs::show_active(model);
    crate::tabs::focus_active(model, tx);
}

/// Closing a window's tab hides it. tmux keeps the window running. The
/// caller drops the tab and its surfaces.
pub(crate) fn hide(model: &mut Model, index: usize) {
    let Some((group, window)) = model
        .tabs
        .get(index)
        .and_then(|tab| Some((tab.group?, tab.window?)))
    else {
        return;
    };
    let Some(mux) = model.muxes.iter_mut().find(|mux| mux.group == group) else {
        return;
    };
    mux.hidden.insert(window);
    let panes = mux
        .windows
        .iter()
        .find(|one| one.id == window)
        .map(|one| tmux::panes(&one.layout))
        .unwrap_or_default();
    let mut live = mux.panes.lock().expect("panes");
    for pane in panes {
        live.live.remove(&pane);
        live.sizes.remove(&pane);
        mux.surfaces.remove(&pane);
    }
}

/// `group:window`, from the menu. The window's tab comes back selected and
/// its panes redraw from tmux.
pub(crate) fn show(model: &mut Model, id: &str) -> bool {
    let Some((group, window)) = id
        .split_once(':')
        .and_then(|(group, window)| Some((group.parse().ok()?, window.parse().ok()?)))
    else {
        return false;
    };
    let group = TabGroupId(group);
    let Some(index) = model.muxes.iter().position(|mux| mux.group == group) else {
        return false;
    };
    let mux = &mut model.muxes[index];
    if !mux.hidden.remove(&window) {
        return false;
    }
    let panes = mux
        .windows
        .iter()
        .find(|one| one.id == window)
        .map(|one| tmux::panes(&one.layout))
        .unwrap_or_default();
    {
        let mut held = mux.panes.lock().expect("panes");
        for pane in &panes {
            held.early.remove(pane);
        }
    }
    for pane in panes {
        let _ = mux.input.send(tmux::capture(pane).into_bytes());
    }
    sync_tabs(model, index);
    if let Some(at) = tab_of(model, group, window) {
        model.active = at;
        crate::tabs::show_active(model);
    }
    true
}

/// The selected tab's session, window, and focused pane.
fn focused(model: &Model) -> Option<(usize, u32, u32)> {
    let tab = model.tabs.get(model.active)?;
    let window = tab.window?;
    let index = model
        .muxes
        .iter()
        .position(|mux| Some(mux.group) == tab.group)?;
    let surface = crate::tabs::surface_of(tab)?;
    let pane = model.muxes[index]
        .surfaces
        .iter()
        .find(|(_, id)| **id == surface)
        .map(|(pane, _)| *pane)?;
    Some((index, window, pane))
}

/// A new tab on a session's tab is a new tmux window. tmux reports it back.
/// The session behind tab `index` and the tmux window it shows.
pub(crate) fn window_of(model: &Model, index: usize) -> Option<(usize, u32)> {
    let tab = model.tabs.get(index)?;
    let mux = model
        .muxes
        .iter()
        .position(|mux| Some(mux.group) == tab.group)?;
    Some((mux, tab.window?))
}

/// Closing tab `index` kills its window: a session's tab whose link is up and
/// whose profile does not keep windows on close.
pub(crate) fn kills(model: &Model, index: usize) -> bool {
    let Some((at, _)) = window_of(model, index) else {
        return false;
    };
    let mux = &model.muxes[at];
    let lost = model
        .tab_groups
        .iter()
        .any(|entry| entry.id == mux.group && entry.lost);
    let detach = model.config.on_close(&mux.profile) == crate::settings::OnClose::Detach;
    !lost && !detach
}

/// The selected tab's focused pane, closed in its session.
pub(crate) fn pane_close(model: &Model) -> Option<Close> {
    let (index, _, pane) = focused(model)?;
    let group = model.muxes[index].group;
    Some(Close::SessionPane { group, pane })
}

/// Tab `index`'s window, closed in its session.
pub(crate) fn window_close(model: &Model, index: usize) -> Option<Close> {
    let (at, window) = window_of(model, index)?;
    let group = model.muxes[at].group;
    Some(Close::SessionWindow { group, window })
}

/// tmux kills the pane, and its window with the last one, or the window, as
/// iTerm2's close does. The tab goes when tmux reports the window gone.
pub(crate) fn kill(model: &Model, close: Close) {
    let (group, command) = match close {
        Close::SessionPane { group, pane } => (group, tmux::kill_pane(pane)),
        Close::SessionWindow { group, window } => (group, tmux::kill_window(window)),
        Close::Pane(_) | Close::Tab(_) | Close::Hide { .. } => return,
    };
    if let Some(mux) = model.muxes.iter().find(|mux| mux.group == group) {
        let _ = mux.input.send(command.into_bytes());
    }
}

/// Asks the multiplexer, off the main thread, what other than a shell runs
/// where `close` would end it. An answer that does not come reads as nothing.
pub(crate) fn ask_running(model: &Model, close: Close) {
    let (group, args) = match close {
        Close::SessionPane { group, pane } => (
            group,
            ["display-message", "-p", "-t", &format!("%{pane}"), CURRENT].map(String::from),
        ),
        Close::SessionWindow { group, window } => (
            group,
            ["list-panes", "-t", &format!("@{window}"), "-F", CURRENT].map(String::from),
        ),
        Close::Pane(_) | Close::Tab(_) | Close::Hide { .. } => return,
    };
    let Some(mux) = model.muxes.iter().find(|mux| mux.group == group) else {
        return;
    };
    let mut command = mux.target.command(&args);
    let shared = Arc::clone(&model.shared);
    thread::spawn(move || {
        let out = command.stdin(Stdio::null()).stderr(Stdio::null()).output();
        let running = out
            .ok()
            .filter(|out| out.status.success())
            .map(|out| {
                String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .map(str::trim)
                    .filter(|name| !name.is_empty() && !crate::closing::is_shell(name))
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        shared.push_running(close, running);
    });
}

const CURRENT: &str = "#{pane_current_command}";

/// The session keeps running in tmux. Every tab of it goes from here.
pub(crate) fn detach(model: &mut Model, index: usize, tx: &mut Tx) {
    if let Some((mux, _)) = window_of(model, index) {
        end(model, mux, tx);
    }
}

/// The host a session's target connects to, for the tab label above it.
pub(crate) fn host_of(model: &Model, group: TabGroupId) -> Option<&str> {
    model
        .muxes
        .iter()
        .find(|mux| mux.group == group)
        .and_then(|mux| mux.target.host.as_deref())
}

pub(crate) fn open_window(model: &Model) -> bool {
    let Some((index, ..)) = focused(model) else {
        return false;
    };
    let _ = model.muxes[index]
        .input
        .send(tmux::new_window().into_bytes());
    true
}

/// False when the selected tab is not a session's.
pub(crate) fn split(model: &Model, axis: Axis) -> bool {
    let Some((index, _, pane)) = focused(model) else {
        return false;
    };
    let axis = match axis {
        Axis::Horizontal => term_mux::Axis::Horizontal,
        Axis::Vertical => term_mux::Axis::Vertical,
    };
    let _ = model.muxes[index]
        .input
        .send(tmux::split_window(pane, axis).into_bytes());
    true
}

/// A divider drag on a session's tab. `surface` heads the side that takes
/// `cells`. False when the selected tab is not tmux's.
pub(crate) fn resize(model: &mut Model, surface: SurfaceId, axis: Axis, cells: u16) -> bool {
    let Some((index, ..)) = focused(model) else {
        return false;
    };
    let mux = &mut model.muxes[index];
    let Some(pane) = mux
        .surfaces
        .iter()
        .find(|(_, id)| **id == surface)
        .map(|(pane, _)| *pane)
    else {
        return true;
    };
    if mux.resized != Some((pane, axis, cells)) {
        mux.resized = Some((pane, axis, cells));
        let tmux_axis = match axis {
            Axis::Horizontal => term_mux::Axis::Horizontal,
            Axis::Vertical => term_mux::Axis::Vertical,
        };
        let _ = mux
            .input
            .send(tmux::resize_pane(pane, tmux_axis, cells).into_bytes());
    }
    true
}

/// The cells a split window's area holds, from its layout.
pub(crate) fn fill(model: &mut Model, group: TabGroupId, cells: (u16, u16)) {
    if let Some(mux) = model.muxes.iter_mut().find(|mux| mux.group == group) {
        mux.slot = Some(cells);
    }
}

/// Tell tmux the size the selected window has here, and which pane has focus.
pub(crate) fn report(model: &mut Model) {
    let Some((index, window, pane)) = focused(model) else {
        return;
    };
    let cell_px = crate::tabs::surface_of(&model.tabs[model.active])
        .and_then(|id| model.terminal.get(id))
        .map(|host| host.cell_px)
        .filter(|(w, h)| *w > 0 && *h > 0);
    let size = match &model.tabs[model.active].root {
        Node::Leaf(leaf) => model
            .terminal
            .get(leaf.surface)
            .map(|host| (host.cols, host.rows))
            .filter(|(cols, rows)| *cols > 0 && *rows > 0),
        Node::Split { .. } => model.muxes[index].slot,
    };
    let mux = &mut model.muxes[index];
    if let Some(cell_px) = cell_px {
        mux.panes.lock().expect("panes").cell_px = cell_px;
    }
    if let Some((cols, rows)) = size.filter(|size| mux.reported != Some(*size)) {
        mux.reported = Some((cols, rows));
        let mut commands = tmux::refresh_client(cols, rows);
        for window in &mux.windows {
            let Some(basis) = mux.basis.get(&window.id) else {
                continue;
            };
            let scaled = basis.scaled(cols, rows);
            if matches!(scaled, Layout::Split { .. }) && scaled != window.layout {
                commands.push_str(&tmux::select_layout(window.id, &scaled));
                mux.sent.insert(window.id, scaled);
            }
        }
        let _ = mux.input.send(commands.into_bytes());
    }
    if mux.selected != Some((window, pane)) {
        mux.selected = Some((window, pane));
        let _ = mux.input.send(tmux::select(window, pane).into_bytes());
    }
}

/// Every hidden window, and the sessions to open.
pub(crate) fn menu(model: &Model, mut menu: PopupMenu) -> PopupMenu {
    menu = hidden(model, menu);
    for program in [Program::Tmux, Program::Rmux] {
        menu = program_menu(model, &Target::local(program), menu);
    }
    menu
}

/// Asks every host a profile names for its sessions, so the menu has them the first time it opens.
pub(crate) fn prefetch(model: &Model) {
    for target in remote_targets(model) {
        remote::listing(&target);
    }
}

/// The hosts and servers a session profile or an open group names, for each program.
fn remote_targets(model: &Model) -> Vec<Target> {
    let mut targets: Vec<Target> = model
        .config
        .profiles
        .values()
        .filter_map(profile_target)
        .map(|(target, _)| target)
        .chain(model.muxes.iter().map(|mux| mux.target.clone()))
        .chain(model.hosts.iter().cloned())
        .filter(|target| *target != Target::local(target.program))
        .collect();
    targets.sort_by(|a, b| {
        (a.program.name(), &a.host, &a.socket).cmp(&(b.program.name(), &b.host, &b.socket))
    });
    targets.dedup();
    targets
}

/// A host's or server's entry in its program's submenu: a new session there,
/// and the sessions it last listed.
fn host_menu(model: &Model, target: &Target, menu: PopupMenu) -> PopupMenu {
    let place = target.place();
    let id = |action: &str| {
        let server = target
            .socket
            .as_ref()
            .map_or(String::new(), |s| format!("/{s}"));
        let host = target
            .host
            .as_ref()
            .map_or(String::new(), |h| format!("@{h}"));
        format!("{}-{action}{server}{host}", target.program.name())
    };
    let sessions = match remote::listing(target) {
        remote::Listed::Missing => {
            let missing = PopupItem::new(id("missing"), "Not Installed").enabled(false);
            return menu.submenu(place, PopupMenu::new().item(missing));
        }
        remote::Listed::Asking => vec![PopupItem::new(id("asking"), "Listing…").enabled(false)],
        remote::Listed::Unreachable(said) => {
            vec![PopupItem::new(id("unreachable"), said.as_str()).enabled(false)]
        }
        remote::Listed::Sessions(sessions) => sessions
            .iter()
            .filter(|session| !attached_here(model, target, session))
            .map(|session| PopupItem::new(format!("{}:{session}", id("attach")), session.as_str()))
            .collect(),
    };
    menu.submenu(
        place,
        PopupMenu::new()
            .item(PopupItem::new(id("new"), "New Session"))
            .item(PopupItem::new(id("named"), "New Named Session…"))
            .separator()
            .items(sessions),
    )
}

/// A program's submenu, when it is installed here or a host names it. Its ids
/// are the program's name, a dash, and the action.
fn program_menu(model: &Model, target: &Target, menu: PopupMenu) -> PopupMenu {
    let name = target.program.name();
    let remote: Vec<Target> = remote_targets(model)
        .into_iter()
        .filter(|remote| remote.program == target.program)
        .collect();
    let submenu = match sessions(target) {
        None if remote.is_empty() => return menu,
        None => PopupMenu::new(),
        Some(sessions) => {
            // Greyed out, rather than gone, when every session is already open here.
            let attach: Vec<PopupItem> = sessions
                .iter()
                .filter(|session| !attached_here(model, target, session))
                .map(|session| PopupItem::new(format!("{name}-attach:{session}"), session.as_str()))
                .collect();
            let open = !attach.is_empty();
            let submenu = PopupMenu::new()
                .item(PopupItem::new(format!("{name}-new"), "New Session"))
                .item(PopupItem::new(
                    format!("{name}-named"),
                    "New Named Session…",
                ))
                .separator()
                .submenu_enabled("Attach Session", PopupMenu::new().items(attach), open);
            match remote.is_empty() {
                true => submenu,
                false => submenu.separator(),
            }
        }
    };
    let submenu = remote
        .iter()
        .fold(submenu, |submenu, remote| host_menu(model, remote, submenu))
        .separator()
        .item(PopupItem::new(format!("{name}-host"), "Connect to Host…"));
    menu.separator().submenu(name, submenu)
}

/// A menu id from [`program_menu`]. True when it was one.
pub(crate) fn menu_action(model: &mut Model, id: &str) -> bool {
    let Some((program, action)) = id.split_once('-') else {
        return false;
    };
    let Some(program) = Program::from_name(program) else {
        return false;
    };
    let Some((target, action)) = parse_action(program, action) else {
        return false;
    };
    match action {
        Action::New => open_session(model, &target, Session::New),
        Action::Named => ask_name(model, target),
        Action::Host => model.name_prompt = Some(NamePrompt::new(Naming::Host(program), "")),
        Action::Attach(session) => open_session(model, &target, Session::Attach(session)),
    }
    true
}

enum Action<'a> {
    New,
    Named,
    Host,
    Attach(&'a str),
}

/// `new`, `named`, `host`, or `attach:SESSION`. After the verb, `/SERVER` names a
/// server other than the default and `@HOST` a host. tmux turns a `:` in a
/// session name into `_`, so an attach's last `:` splits off its session; a host
/// may have its own, as `::1` does. [`crate::settings::server_ok`] keeps `@` out of a server.
fn parse_action(program: Program, action: &str) -> Option<(Target, Action<'_>)> {
    let (verb, rest) = action.split_at(action.find(['/', '@', ':']).unwrap_or(action.len()));
    let (rest, session) = match verb {
        "attach" => rest
            .rsplit_once(':')
            .map(|(rest, session)| (rest, Some(session)))?,
        _ => (rest, None),
    };
    let (server, host) = match rest.split_once('@') {
        Some((server, host)) => (server, Some(host.to_owned())),
        None => (rest, None),
    };
    let socket = match server {
        "" => None,
        server => Some(server.strip_prefix('/')?.to_owned()),
    };
    let action = match (verb, session) {
        ("new", None) => Action::New,
        ("named", None) => Action::Named,
        ("host", None) if host.is_none() && socket.is_none() => Action::Host,
        ("attach", Some(session)) => Action::Attach(session),
        _ => return None,
    };
    let target = Target {
        program,
        host,
        socket,
    };
    Some((target, action))
}

/// One Hidden Windows entry. Its windows, or with several sessions a submenu each. A
/// window goes by its tmux index, since windows running the same program share a name.
fn hidden(model: &Model, menu: PopupMenu) -> PopupMenu {
    let mut sessions: Vec<(&str, Vec<PopupItem>)> = Vec::new();
    for mux in &model.muxes {
        let windows: Vec<PopupItem> = mux
            .windows
            .iter()
            .filter(|window| mux.hidden.contains(&window.id))
            .map(|window| {
                PopupItem::new(
                    format!("show-window:{}:{}", mux.group.0, window.id),
                    format!("{}: {}", window.index, window.name),
                )
            })
            .collect();
        if windows.is_empty() {
            continue;
        }
        let session = model
            .tab_groups
            .iter()
            .find(|group| group.id == mux.group)
            .map_or("tmux", |group| group.label.as_str());
        sessions.push((session, windows));
    }
    let list = match sessions.len() {
        0 => return menu,
        1 => PopupMenu::new().items(sessions.pop().expect("one session").1),
        _ => sessions
            .into_iter()
            .fold(PopupMenu::new(), |list, (session, windows)| {
                list.submenu(session, PopupMenu::new().items(windows))
            }),
    };
    menu.separator().submenu("Hidden Windows", list)
}

fn attached_here(model: &Model, target: &Target, session: &str) -> bool {
    let label = target.label(session);
    model.muxes.iter().any(|mux| {
        mux.target == *target
            && model
                .tab_groups
                .iter()
                .any(|group| group.id == mux.group && group.label == label)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::time::{Duration, Instant};

    /// A server of the test's own, gone with the test.
    struct Server(Target);

    impl Server {
        fn run(&self, args: &[&str]) -> Command {
            let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
            self.0.command(&args)
        }
    }

    impl Server {
        /// tmux leaves its socket file behind on `kill-server`, so it goes by hand.
        /// A server whose last session ended has exited and cannot say where the
        /// file is, so tmux's own rule names it.
        fn stop(&self) {
            let Some(name) = &self.0.socket else {
                return;
            };
            let socket = self
                .run(&["display-message", "-p", "#{socket_path}"])
                .stderr(Stdio::null())
                .output()
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
                .unwrap_or_default();
            let _ = self.run(&["kill-server"]).stderr(Stdio::null()).status();
            let path = match socket.as_str() {
                "" => format!(
                    "\"${{TMUX_TMPDIR:-/tmp}}/tmux-$(id -u)\"/{}",
                    target::quote(name)
                ),
                socket => target::quote(socket),
            };
            let script = format!("rm -f -- {path}");
            let _ = match &self.0.host {
                None => Command::new("sh").args(["-c", &script]).status(),
                Some(host) => Command::new("ssh")
                    .args(["-T", "-o", "BatchMode=yes", "--", host])
                    .arg(script)
                    .status(),
            };
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            self.stop();
        }
    }

    fn attached(name: &str) -> Option<(Server, Model, TabGroupId)> {
        attached_on(Program::Tmux, name)
    }

    /// On the host `RUNE_TERM_SSH_HOST` names; without it the ssh tests skip.
    fn attached_over_ssh(name: &str) -> Option<(Server, Model, TabGroupId)> {
        let Ok(host) = std::env::var("RUNE_TERM_SSH_HOST") else {
            eprintln!("RUNE_TERM_SSH_HOST is not set: skipped");
            return None;
        };
        let server = Server(Target {
            program: Program::Tmux,
            host: Some(host),
            socket: Some(format!("rune-term-{}-{name}", std::process::id())),
        });
        let mut model = crate::model::init();
        delegate::setup(&mut model, Arc::new(|| {}));
        let args: Vec<String> = [
            "-f",
            "/dev/null",
            "-C",
            "new-session",
            "-A",
            "-s",
            name,
            "/bin/sh",
        ]
        .iter()
        .map(|arg| (*arg).to_owned())
        .collect();
        let group = attach(&mut model, &server.0, &args).expect("ssh");
        Some((server, model, group))
    }

    /// A machine without the program skips these tests rather than failing them.
    fn attached_on(program: Program, name: &str) -> Option<(Server, Model, TabGroupId)> {
        let installed = Command::new(program.name())
            .arg("-V")
            .output()
            .is_ok_and(|out| out.status.success());
        if !installed {
            eprintln!("{} is not installed: skipped", program.name());
            return None;
        }
        let server = Server(Target {
            program,
            host: None,
            socket: Some(format!("rune-term-{}-{name}", std::process::id())),
        });
        let mut model = crate::model::init();
        delegate::setup(&mut model, Arc::new(|| {}));
        let args: Vec<String> = [
            "-f",
            "/dev/null",
            "-C",
            "new-session",
            "-A",
            "-s",
            name,
            "/bin/sh",
            ";",
            "set",
            "-g",
            "default-shell",
            "/bin/sh",
        ]
        .iter()
        .map(|arg| (*arg).to_owned())
        .collect();
        let group = attach(&mut model, &server.0, &args).expect("tmux");
        Some((server, model, group))
    }

    fn until(model: &mut Model, mut done: impl FnMut(&mut Model) -> bool) -> bool {
        // Generous: with the whole suite running, a dozen tmux servers answer
        // in their own time. A passing wait returns as soon as it is true.
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            delegate::poll(model, 0.0, &mut Tx::default());
            if done(model) {
                return true;
            }
            thread::sleep(Duration::from_millis(10));
        }
        false
    }

    fn screen(model: &mut Model, surface: SurfaceId) -> String {
        let Some(host) = model.terminal.get_mut(surface) else {
            return String::new();
        };
        host.render.update();
        (0..host.render.lines())
            .map(|line| host.render.text_row(line))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn leaves(node: &Node) -> usize {
        match node {
            Node::Leaf(_) => 1,
            Node::Split { left, right, .. } => leaves(left) + leaves(right),
        }
    }

    /// A key event straight to a pane's surface, as the input path delivers it.
    fn send_key(model: &mut Model, pane: SurfaceId, key: term_vt::Key, mods: term_vt::Modifiers) {
        model
            .terminal
            .get(pane)
            .unwrap()
            .surface
            .key(&term_vt::KeyEvent {
                action: term_vt::KeyAction::Press,
                key: Some(key),
                mods,
                consumed_mods: term_vt::Modifiers::empty(),
                text: None,
                composing: false,
            });
    }

    /// Read a file on the server's host, or locally when it has none.
    fn host_read(server: &Server, path: &str) -> Vec<u8> {
        match &server.0.host {
            Some(host) => Command::new("ssh")
                .args([
                    "-T",
                    "-o",
                    "BatchMode=yes",
                    "-o",
                    "ConnectTimeout=10",
                    "--",
                    host,
                ])
                .arg(format!("cat {}", target::quote(path)))
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .map(|out| out.stdout)
                .unwrap_or_default(),
            None => std::fs::read(path).unwrap_or_default(),
        }
    }

    /// Remove a file on the server's host, or locally when it has none.
    fn host_rm(server: &Server, path: &str) {
        match &server.0.host {
            Some(host) => {
                let _ = Command::new("ssh")
                    .args([
                        "-T",
                        "-o",
                        "BatchMode=yes",
                        "-o",
                        "ConnectTimeout=10",
                        "--",
                        host,
                    ])
                    .arg(format!("rm -f {}", target::quote(path)))
                    .stdin(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            None => {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    /// Read a local file once it holds `len` bytes, or when 20 s pass.
    fn read_when(path: &str, len: usize) -> Vec<u8> {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let got = std::fs::read(path).unwrap_or_default();
            if got.len() >= len || Instant::now() >= deadline {
                return got;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// Whether a file exists on the server's host, or locally when it has none.
    fn host_exists(server: &Server, path: &str) -> bool {
        match &server.0.host {
            Some(host) => Command::new("ssh")
                .args([
                    "-T",
                    "-o",
                    "BatchMode=yes",
                    "-o",
                    "ConnectTimeout=10",
                    "--",
                    host,
                ])
                .arg(format!("test -e {}", target::quote(path)))
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success()),
            None => std::path::Path::new(path).exists(),
        }
    }

    /// Read a file once it holds `len` bytes, or when 20 s pass: under a full
    /// test suite the round trip through tmux can outlast a fixed sleep.
    fn host_read_when(server: &Server, path: &str, len: usize) -> Vec<u8> {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let got = host_read(server, path);
            if got.len() >= len || Instant::now() >= deadline {
                return got;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// Keys sent to a session's pane arrive there in the form its own modes
    /// ask for: legacy bytes by default, application SS3 and kitty CSI u once
    /// the pane turns those modes on.
    fn session_pane_receives_keys_as_its_modes_say(name: &str, ssh: bool) {
        let harness: fn(&str) -> Option<(Server, Model, TabGroupId)> =
            if ssh { attached_over_ssh } else { attached };
        let legacy = format!("/tmp/rune-term-pane-keys-{name}-{}", std::process::id());
        let Some((server, mut model, _group)) = harness(name) else {
            return;
        };
        assert!(until(&mut model, |m| m.tabs.len() == 2));
        let pane = crate::tabs::surface_of(&model.tabs[model.active]).unwrap();
        host_rm(&server, &legacy);
        model
            .terminal
            .get(pane)
            .unwrap()
            .surface
            .text(&format!("stty raw -echo; cat > {legacy}\r"));
        // cat creates the file only after stty ran; before that the tty is
        // still canonical and its VKILL would eat a control byte like ctrl+u.
        let deadline = Instant::now() + Duration::from_secs(60);
        while !host_exists(&server, &legacy) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
        assert!(
            host_exists(&server, &legacy),
            "cat never started in the pane"
        );
        send_key(
            &mut model,
            pane,
            term_vt::Key::Char('u'),
            term_vt::Modifiers::CTRL,
        );
        send_key(
            &mut model,
            pane,
            term_vt::Key::Home,
            term_vt::Modifiers::empty(),
        );
        send_key(
            &mut model,
            pane,
            term_vt::Key::End,
            term_vt::Modifiers::empty(),
        );
        let got = host_read_when(&server, &legacy, 7);
        assert_eq!(
            got,
            b"\x15\x1b[H\x1b[F".to_vec(),
            "legacy ctrl-u/home/end wrong: {got:02x?}"
        );

        // The pane turns on application cursor mode (vim's DECCKM) and kitty
        // disambiguation (a TUI's push) before cat starts, in a fresh session:
        // the mux surface must see them through %output, so the same keys go
        // out in the new modes' forms.
        let modes = format!("{legacy}-modes");
        let Some((server2, mut model2, _group2)) = harness(&format!("{name}b")) else {
            return;
        };
        assert!(until(&mut model2, |m| m.tabs.len() == 2));
        let pane2 = crate::tabs::surface_of(&model2.tabs[model2.active]).unwrap();
        host_rm(&server2, &modes);
        model2.terminal.get(pane2).unwrap().surface.text(&format!(
            "stty raw -echo; printf '\\033[?1h\\033[>1u'; cat > {modes}\r"
        ));
        // Raw mode has no echo: wait for the DECCKM byte to return instead.
        let mode_seen = until(&mut model2, |m| {
            m.terminal.get(pane2).unwrap().surface.full_mode() & (1 << 1) != 0
        });
        assert!(mode_seen, "the pane's DECCKM never reached the mux surface");
        send_key(
            &mut model2,
            pane2,
            term_vt::Key::Home,
            term_vt::Modifiers::empty(),
        );
        send_key(
            &mut model2,
            pane2,
            term_vt::Key::Char('u'),
            term_vt::Modifiers::CTRL,
        );
        send_key(
            &mut model2,
            pane2,
            term_vt::Key::End,
            term_vt::Modifiers::empty(),
        );
        let got = host_read_when(&server2, &modes, 13);
        assert_eq!(
            got,
            b"\x1bOH\x1b[117;5u\x1bOF".to_vec(),
            "app-cursor/kitty home/ctrl-u/end wrong: {got:02x?}"
        );
    }

    #[test]
    fn a_session_pane_receives_keys_as_its_modes_say() {
        session_pane_receives_keys_as_its_modes_say("keymodes", false);
    }

    #[test]
    fn a_session_pane_over_ssh_receives_keys_as_its_modes_say() {
        session_pane_receives_keys_as_its_modes_say("keymodessh", true);
    }

    /// A new window on the session behind the selected tab becomes the
    /// selected tab once tmux reports it back.
    fn new_session_window_takes_focus(name: &str, ssh: bool) {
        let harness: fn(&str) -> Option<(Server, Model, TabGroupId)> =
            if ssh { attached_over_ssh } else { attached };
        let Some((_server, mut model, group)) = harness(name) else {
            return;
        };
        assert!(until(&mut model, |m| m.tabs.len() == 2));
        let before = model.active;
        let before_window = model.tabs[before].window;
        assert!(open_window(&model));
        assert!(
            until(&mut model, |m| {
                m.tabs.len() == 3
                    && m.tabs[m.active].group == Some(group)
                    && m.tabs[m.active].window.is_some()
                    && m.tabs[m.active].window != before_window
            }),
            "focus did not move to the new session tab (active={} before={before})",
            model.active
        );
    }

    #[test]
    fn a_new_window_on_a_session_takes_focus() {
        new_session_window_takes_focus("winfocus", false);
    }

    #[test]
    fn a_new_window_on_a_session_over_ssh_takes_focus() {
        new_session_window_takes_focus("winfocussh", true);
    }

    #[cfg(feature = "pty")]
    #[test]
    fn a_restored_session_replays_its_panes_input_modes() {
        let file = format!("/tmp/rune-term-modesnap-{}", std::process::id());
        let _ = std::fs::remove_file(&file);
        let Some((_s1, mut m1, _g1)) = attached("modesnap") else {
            return;
        };
        assert!(until(&mut m1, |m| m.tabs.len() == 2));
        let pane1 = crate::tabs::surface_of(&m1.tabs[m1.active]).unwrap();
        m1.terminal.get(pane1).unwrap().surface.text(&format!(
            "stty raw -echo; printf '\\033[?1h\\033[>1u'; cat > {file}\r"
        ));
        assert!(until(&mut m1, |m| {
            m.terminal.get(pane1).unwrap().surface.full_mode() & (1 << 1) != 0
        }));
        send_key(
            &mut m1,
            pane1,
            term_vt::Key::Char('c'),
            term_vt::Modifiers::CTRL,
        );
        let before = read_when(&file, 7);
        assert_eq!(
            before,
            b"\x1b[99;5u".to_vec(),
            "ctrl+c on the first attach: {before:02x?}"
        );

        // What the exit hook saves for a restart.
        let snap = snapshot(&m1);
        let entry = snap
            .iter()
            .find(|s| s.session.as_deref() == Some("modesnap"))
            .expect("the snapshot has the session");
        assert!(
            entry
                .modes
                .iter()
                .any(|m| m.mode & (1 << 1) != 0 && m.kitty & 1 != 0),
            "the snapshot lacks the pane's modes: {:?}",
            entry.modes
        );

        // A restart: a fresh attach to the same session. tmux replays only the
        // pane's current cells, so the fresh surface starts with no modes...
        let Some((_s2, mut m2, _g2)) = attached("modesnap") else {
            return;
        };
        assert!(until(&mut m2, |m| m.tabs.len() == 2));
        let index = m2
            .muxes
            .iter()
            .position(|m| m.session.as_deref() == Some("modesnap"))
            .unwrap();
        let pane2 = crate::tabs::surface_of(&m2.tabs[m2.active]).unwrap();
        assert!(
            m2.terminal.get(pane2).unwrap().surface.full_mode() & (1 << 1) == 0,
            "the reattached surface should start without the pane's modes"
        );

        // ...and the saved modes are replayed when the surface is created, as
        // restore_saved leaves them on the mux.
        m2.muxes[index].restored = true;
        m2.muxes[index].saved_modes = entry
            .modes
            .iter()
            .map(|m| (m.pane, (m.mode, m.kitty)))
            .collect();
        let (tmux_pane, old_id) = m2.muxes[index]
            .surfaces
            .iter()
            .find(|(_, id)| **id == pane2)
            .map(|(pane, id)| (*pane, *id))
            .unwrap();
        release(&mut m2, index, tmux_pane, old_id);
        sync_tabs(&mut m2, index);
        let pane2 = crate::tabs::surface_of(&m2.tabs[m2.active]).unwrap();
        assert!(
            m2.terminal.get(pane2).unwrap().surface.full_mode() & (1 << 1) != 0,
            "the saved modes were not replayed into the reattached pane"
        );
        send_key(
            &mut m2,
            pane2,
            term_vt::Key::Char('c'),
            term_vt::Modifiers::CTRL,
        );
        let after = read_when(&file, 14);
        assert_eq!(
            after,
            b"\x1b[99;5u\x1b[99;5u".to_vec(),
            "ctrl+c after the restore: {after:02x?}"
        );
    }

    #[test]
    fn a_session_is_a_group_and_its_pane_takes_keys() {
        session_takes_keys(Program::Tmux);
    }

    #[test]
    fn a_session_is_a_group_and_its_pane_takes_keys_in_rmux() {
        session_takes_keys(Program::Rmux);
    }

    fn session_takes_keys(program: Program) {
        let Some((server, mut model, group)) = attached_on(program, "keys") else {
            return;
        };
        assert!(
            until(&mut model, |model| model.tabs.len() == 2),
            "the window did not become a tab"
        );
        assert_eq!(model.tabs[model.active].group, Some(group));
        assert_eq!(
            model
                .tab_groups
                .iter()
                .find(|g| g.id == group)
                .unwrap()
                .label,
            server.0.label("keys")
        );
        let pane = crate::tabs::surface_of(&model.tabs[model.active]).unwrap();
        model
            .terminal
            .get(pane)
            .unwrap()
            .surface
            .text("echo $((6*7))\r");
        assert!(
            until(&mut model, |model| screen(model, pane).contains("\n42")),
            "the answer did not come back: {}",
            screen(&mut model, pane)
        );
    }

    #[test]
    fn a_split_is_two_leaves_and_a_hidden_window_comes_back_redrawn() {
        let Some((_server, mut model, group)) = attached("split") else {
            return;
        };
        assert!(until(&mut model, |model| model.tabs.len() == 2));
        let first = crate::tabs::surface_of(&model.tabs[model.active]).unwrap();
        model
            .terminal
            .get(first)
            .unwrap()
            .surface
            .text("echo marker\r");
        assert!(until(&mut model, |model| screen(model, first)
            .contains("\nmarker")));
        split(&model, Axis::Horizontal);
        assert!(
            until(&mut model, |model| leaves(&model.tabs[model.active].root)
                == 2),
            "the split did not reach the tree"
        );

        let window = model.tabs[model.active].window;
        let active = model.active;
        crate::tabs::close(&mut model, active, &mut Tx::default());
        assert_eq!(model.tabs.len(), 1);
        assert!(model.terminal.get(first).is_none());
        let menu = format!("{}:{}", group.0, window.unwrap());
        let item = hidden(&model, PopupMenu::new())
            .find(&format!("show-window:{menu}"))
            .map(|item| item.title().to_owned());
        // `/bin/sh` names the window `sh` or `bash`, depending on the system.
        assert!(
            item.as_ref().is_some_and(|title| title.starts_with("0: ")),
            "{item:?}"
        );
        assert!(show(&mut model, &menu));
        assert_eq!(model.tabs[model.active].window, window);
        assert_eq!(leaves(&model.tabs[model.active].root), 2);
        let mut back = Vec::new();
        crate::tabs::walk(&model.tabs[model.active].root, &mut |leaf| {
            back.push(leaf.surface)
        });
        assert!(
            until(&mut model, |model| back
                .iter()
                .any(|id| screen(model, *id).contains("\nmarker"))),
            "the shown window was not redrawn"
        );
    }

    #[test]
    fn the_server_going_away_closes_its_tabs_only() {
        let Some((server, mut model, group)) = attached("exit") else {
            return;
        };
        assert!(until(&mut model, |model| model.tabs.len() == 2));
        server.stop();
        assert!(
            until(&mut model, |model| model.tabs.len() == 1),
            "the session's tab outlived it"
        );
        assert_eq!(model.tabs[0].group, None);
        assert!(model.tab_groups.iter().all(|g| g.id != group));
        assert_eq!(model.terminal.len(), 1);
    }

    #[test]
    fn a_divider_drag_resizes_the_pane_in_tmux() {
        divider_drag_resizes(Program::Tmux);
    }

    #[test]
    fn a_divider_drag_resizes_the_pane_in_tmux_in_rmux() {
        divider_drag_resizes(Program::Rmux);
    }

    fn divider_drag_resizes(program: Program) {
        let Some((_server, mut model, _group)) = attached_on(program, "resize") else {
            return;
        };
        assert!(until(&mut model, |model| model.tabs.len() == 2));
        split(&model, Axis::Horizontal);
        assert!(until(&mut model, |model| leaves(
            &model.tabs[model.active].root
        ) == 2));
        let Some((Axis::Horizontal, cells, left)) =
            crate::split::divider(&model.tabs[model.active].root, &[])
        else {
            panic!("a side-by-side split");
        };
        assert!(resize(&mut model, left, Axis::Horizontal, cells - 10));
        assert!(
            until(&mut model, |model| {
                crate::split::divider(&model.tabs[model.active].root, &[])
                    .is_some_and(|(_, now, _)| now == cells - 10)
            }),
            "tmux did not report the new layout"
        );
    }

    /// The far end, not this copy, decides what a resized pane holds.
    #[test]
    fn a_pane_dragged_through_every_size_shows_what_tmux_shows() {
        let Some((server, mut model, _group)) = attached("sweep") else {
            return;
        };
        assert!(until(&mut model, |model| model.tabs.len() == 2));
        // A two-line prompt that, like readline's, goes back up and redraws itself
        // whenever the pane is resized, after history the screen was cleared into.
        let prompt = r#"p() { printf '\033[1A\r\033[Jprompt\n> '; }; trap p WINCH; printf 'old1\nold2\nold3\n\033[H\033[2Jprompt\n> '; while :; do sleep 0.01; done"#;
        let out = server
            .run(&["split-window", "-v", "-t", "sweep:0.0", prompt])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "split-window: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            until(&mut model, |model| leaves(&model.tabs[model.active].root)
                == 2),
            "the split did not reach the tree: {} tabs, active {}",
            model.tabs.len(),
            model.active
        );
        let mut ids = Vec::new();
        crate::tabs::walk(&model.tabs[model.active].root, &mut |leaf| {
            ids.push(leaf.surface)
        });
        let (top, bottom) = (ids[0], ids[1]);
        let mut rt = rune::Runtime::new(
            model,
            crate::chrome::view,
            (800.0, 500.0),
            rune::Env::new(true, 1.0),
        );
        let pump = |rt: &mut rune::Runtime<Model>, ms: u64| {
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                rt.update(|model, tx| {
                    delegate::poll(model, 0.0, tx);
                });
                rt.frame(0.0);
                thread::sleep(Duration::from_millis(5));
            }
        };
        pump(&mut rt, 300);
        let sweep: Vec<u16> = (1..=20).chain((1..20).rev()).chain(1..=11).collect();
        for rows in sweep {
            rt.update(|model, _| {
                resize(model, top, Axis::Vertical, rows);
            });
            pump(&mut rt, 10);
        }
        pump(&mut rt, 500);
        let out = server
            .run(&["capture-pane", "-p", "-t", "sweep:0.1"])
            .output()
            .unwrap();
        let theirs = String::from_utf8_lossy(&out.stdout).trim_end().to_owned();
        let ours = screen(&mut rt.state, bottom).trim_end().to_owned();
        assert_eq!(ours, theirs);
    }

    #[test]
    fn a_pane_split_down_then_right_shows_what_tmux_shows() {
        splits_show_what_tmux_shows("down-right", Axis::Vertical, Axis::Horizontal);
    }

    #[test]
    fn a_pane_split_right_then_down_shows_what_tmux_shows() {
        splits_show_what_tmux_shows("right-down", Axis::Horizontal, Axis::Vertical);
    }

    #[test]
    fn a_window_resized_a_cell_at_a_time_keeps_tmux_proportions() {
        resized_keeps_proportions(Program::Tmux);
    }

    #[test]
    fn a_window_resized_a_cell_at_a_time_keeps_rmux_proportions() {
        resized_keeps_proportions(Program::Rmux);
    }

    fn resized_keeps_proportions(program: Program) {
        let Some((server, model, _group)) = attached_on(program, "scale") else {
            return;
        };
        let size = (800.0, 500.0);
        let mut rt =
            rune::Runtime::new(model, crate::chrome::view, size, rune::Env::new(true, 1.0));
        let pump = |rt: &mut rune::Runtime<Model>, ms: u64| {
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                rt.update(|model, tx| {
                    delegate::poll(model, 0.0, tx);
                });
                rt.frame(0.0);
                thread::sleep(Duration::from_millis(5));
            }
        };
        let widths = || {
            let out = server
                .run(&["list-panes", "-t", "scale:0", "-F", "#{pane_width}"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(|line| line.parse::<u16>().unwrap())
                .collect::<Vec<_>>()
        };
        pump(&mut rt, 300);
        rt.update(|model, _| assert!(split(model, Axis::Horizontal)));
        pump(&mut rt, 500);
        let left = rt.state.muxes[0].surfaces[&0];
        rt.update(|model, _| {
            resize(model, left, Axis::Horizontal, 20);
        });
        pump(&mut rt, 500);
        let before = widths();
        assert_eq!(before.len(), 2);
        let pitch = rt.state.cell_points.0;
        for step in 1..=40 {
            rt.set_viewport((size.0 + pitch * step as f32, size.1), 1.0);
            pump(&mut rt, 20);
        }
        pump(&mut rt, 500);
        let grown = widths();
        let share = f32::from(before[0]) / f32::from(before[0] + before[1]);
        let expected = f32::from(grown[0] + grown[1]) * share;
        assert!(
            (f32::from(grown[0]) - expected).abs() <= 1.0,
            "{before:?} grew to {grown:?}"
        );
        for step in (0..40).rev() {
            rt.set_viewport((size.0 + pitch * step as f32, size.1), 1.0);
            pump(&mut rt, 20);
        }
        pump(&mut rt, 500);
        assert_eq!(widths(), before);
    }

    /// A split inside a split keeps to its own cells, and each pane shows tmux's.
    fn splits_show_what_tmux_shows(name: &str, first: Axis, second: Axis) {
        let Some((server, model, _group)) = attached(name) else {
            return;
        };
        let size = (800.0, 500.0);
        let mut rt =
            rune::Runtime::new(model, crate::chrome::view, size, rune::Env::new(true, 1.0));
        let pump = |rt: &mut rune::Runtime<Model>, ms: u64| {
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                rt.update(|model, tx| {
                    delegate::poll(model, 0.0, tx);
                });
                rt.frame(0.0);
                thread::sleep(Duration::from_millis(5));
            }
        };
        let type_all = |rt: &mut rune::Runtime<Model>| {
            let mut ids = Vec::new();
            crate::tabs::walk(&rt.state.tabs[rt.state.active].root, &mut |leaf| {
                ids.push(leaf.surface)
            });
            for id in ids {
                rt.state
                    .terminal
                    .get(id)
                    .unwrap()
                    .surface
                    .text("seq 1 40\r");
            }
        };
        pump(&mut rt, 300);
        for axis in [first, second] {
            type_all(&mut rt);
            pump(&mut rt, 300);
            rt.update(|model, _| assert!(split(model, axis)));
            pump(&mut rt, 500);
        }
        type_all(&mut rt);
        pump(&mut rt, 800);
        let mut leaves = Vec::new();
        crate::tabs::walk(&rt.state.tabs[rt.state.active].root, &mut |leaf| {
            leaves.push(leaf.mark)
        });
        assert_eq!(leaves.len(), 3);
        for el in rt.elements() {
            let Some(key) = el.key.as_deref() else {
                continue;
            };
            if key.starts_with("pane-") || key.starts_with("divider-") {
                let [x, y, w, h] = el.rect;
                assert!(
                    x + w <= size.0 + 2.0 && y + h <= size.1 + 2.0,
                    "{key} {:?} leaves the window",
                    el.rect
                );
            }
        }
        let panes: Vec<(u32, SurfaceId)> = rt.state.muxes[0]
            .surfaces
            .iter()
            .map(|(pane, id)| (*pane, *id))
            .collect();
        for (pane, id) in panes {
            let out = server
                .run(&["capture-pane", "-p", "-t", &format!("%{pane}")])
                .output()
                .unwrap();
            let theirs = String::from_utf8_lossy(&out.stdout).trim_end().to_owned();
            assert_eq!(screen(&mut rt.state, id).trim_end(), theirs, "pane %{pane}");
        }
    }

    #[test]
    fn a_listed_session_attaches_as_its_own_group() {
        let Some((server, mut model, first)) = attached("listed") else {
            return;
        };
        assert!(until(&mut model, |model| model.tabs.len() == 2));
        server
            .run(&["new-session", "-d", "-s", "work", "/bin/sh"])
            .status()
            .unwrap();
        let listed = sessions(&server.0).expect("tmux is installed");
        assert!(listed.iter().any(|name| name == "work"), "{listed:?}");
        let args = session_args(Session::Attach("work"));
        let second = attach(&mut model, &server.0, &args).expect("tmux");
        assert!(
            until(&mut model, |model| model.tabs.len() == 3
                && attached_here(model, &server.0, "work")),
            "the session did not come in"
        );
        assert_eq!(model.tabs[model.active].group, Some(second));
        assert!(model.tabs.iter().any(|tab| tab.group == Some(first)));
    }

    #[test]
    fn a_named_session_that_exists_is_attached_not_duplicated() {
        named_session_is_attached(Program::Tmux);
    }

    #[test]
    fn a_named_session_that_exists_is_attached_not_duplicated_in_rmux() {
        named_session_is_attached(Program::Rmux);
    }

    fn named_session_is_attached(program: Program) {
        let Some((server, mut model, _first)) = attached_on(program, "named") else {
            return;
        };
        assert!(until(&mut model, |model| model.tabs.len() == 2));
        let args = session_args(Session::Named("named"));
        attach(&mut model, &server.0, &args).expect("tmux");
        assert!(
            until(&mut model, |model| model.tabs.len() == 3),
            "the second client did not come in"
        );
        assert_eq!(sessions(&server.0).unwrap(), ["named"]);
    }

    #[test]
    fn a_session_over_ssh_is_a_group_named_for_its_host() {
        let Some((server, mut model, group)) = attached_over_ssh("remote") else {
            return;
        };
        let host = server.0.host.clone().unwrap();
        assert!(
            until(&mut model, |model| model.tabs.len() == 2),
            "the remote window did not become a tab"
        );
        let label = &model
            .tab_groups
            .iter()
            .find(|g| g.id == group)
            .unwrap()
            .label;
        assert_eq!(*label, format!("remote@{host}"));
        let pane = crate::tabs::surface_of(&model.tabs[model.active]).unwrap();
        model
            .terminal
            .get(pane)
            .unwrap()
            .surface
            .text("uname -s; echo $((6*7))\r");
        assert!(
            until(&mut model, |model| screen(model, pane).contains("\n42")),
            "the answer did not come back: {}",
            screen(&mut model, pane)
        );
    }

    #[test]
    fn a_saved_session_reopens_from_its_profile() {
        let Some((server, mut model, group)) = attached("saved") else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("rune-term-profile-{}", std::process::id()));
        model.config = crate::settings::ConfigFile::default().at_dir(&dir);
        assert!(until(&mut model, |model| model.muxes[0].session.is_some()
            && model.tabs.iter().any(|tab| tab.group == Some(group))));
        let index = model
            .tabs
            .iter()
            .position(|tab| tab.group == Some(group))
            .unwrap();
        ask_profile_name(&mut model, index);
        let name = server.0.label("saved");
        assert_eq!(model.name_prompt.as_ref().unwrap().edit.text, name);
        submit_name(&mut model);
        assert!(model.name_prompt.is_none(), "the name was taken");
        let profile = model.config.profile(&name).expect("the profile");
        let (target, session) = profile_target(profile).expect("a session profile");
        assert_eq!(target, server.0);
        assert_eq!(session.as_deref(), Some("saved"));
        let on_disk = crate::settings::ConfigFile::open(&dir).unwrap();
        assert_eq!(on_disk.profile(&name), Some(profile));

        ask_profile_name(&mut model, index);
        submit_name(&mut model);
        let refused = model
            .name_prompt
            .as_ref()
            .expect("a taken name keeps the prompt");
        assert!(refused
            .error
            .as_deref()
            .is_some_and(|err| err.contains("exists")));
        assert!(model.tab_groups.iter().any(|g| g.id == group));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_local_profile_names_no_session() {
        assert!(profile_target(&crate::settings::Profile::default()).is_none());
        let remote = crate::settings::Profile {
            backend: "rmux".to_owned(),
            host: Some(" box ".to_owned()),
            session: Some(String::new()),
            ..Default::default()
        };
        let (target, session) = profile_target(&remote).unwrap();
        assert_eq!(target.program, Program::Rmux);
        assert_eq!(target.host.as_deref(), Some("box"));
        assert_eq!(session, None, "a blank session starts a new one each time");
    }

    #[test]
    fn a_profile_server_lists_its_sessions_and_attaches_them_there() {
        if sessions(&Target::local(Program::Tmux)).is_none() {
            eprintln!("tmux is not installed: skipped");
            return;
        }
        let name = format!("rune-term-{}-server", std::process::id());
        let server = Server(Target {
            socket: Some(name.clone()),
            ..Target::local(Program::Tmux)
        });
        let started = server
            .run(&[
                "-f",
                "/dev/null",
                "new-session",
                "-d",
                "-s",
                "kept",
                "/bin/sh",
            ])
            .status();
        assert!(started.is_ok_and(|status| status.success()));
        let mut model = crate::model::init();
        delegate::setup(&mut model, Arc::new(|| {}));
        model.config.profiles.insert(
            "other".to_owned(),
            crate::settings::Profile {
                backend: "tmux".to_owned(),
                server: Some(name.clone()),
                ..Default::default()
            },
        );
        let id = format!("tmux-attach/{name}:kept");
        let deadline = Instant::now() + Duration::from_secs(5);
        while menu(&model, PopupMenu::new()).find(&id).is_none() {
            assert!(Instant::now() < deadline, "no {id} in the menu");
            thread::sleep(Duration::from_millis(20));
        }
        assert!(menu_action(&mut model, &id));
        let label = format!("kept ({name})");
        assert!(until(&mut model, |model| model
            .tab_groups
            .iter()
            .any(|g| g.label == label)));
    }

    #[test]
    fn a_roaming_link_that_drops_reconnects_by_itself() {
        if sessions(&Target::local(Program::Tmux)).is_none() {
            eprintln!("tmux is not installed: skipped");
            return;
        }
        let name = format!("rune-term-{}-roam", std::process::id());
        let server = Server(Target {
            socket: Some(name.clone()),
            ..Target::local(Program::Tmux)
        });
        let started = server
            .run(&[
                "-f",
                "/dev/null",
                "new-session",
                "-d",
                "-s",
                "roam",
                "/bin/sh",
            ])
            .status();
        assert!(started.is_ok_and(|status| status.success()));
        let local = std::net::Ipv4Addr::LOCALHOST;
        let (agent_server, ticket) = term_roam::bind((local, 0).into(), local.into()).unwrap();
        let socket = name.clone();
        let spawn: Arc<term_roam::Spawn> = Arc::new(move |args: &[String]| {
            let mut command = term_roam::Command::new("tmux");
            command.args(["-L", &socket]).args(args);
            command
        });
        thread::spawn(move || agent_server.run(spawn, Duration::from_secs(5)));
        let roam = agent::Shared::default();
        roam.lock().unwrap().ticket = Some(ticket);

        let mut model = crate::model::init();
        delegate::setup(&mut model, Arc::new(|| {}));
        let args = session_args(Session::Named("roam"));
        let group = attach_via(&mut model, &server.0, Via::Agent(roam), &args).unwrap();
        let label = server.0.label("roam");
        let shows = |model: &mut Model, lost: bool| {
            model
                .tab_groups
                .iter()
                .any(|g| g.id == group && g.label == label && g.lost == lost)
        };
        assert!(
            until(&mut model, |model| shows(model, false)),
            "never attached"
        );

        // The control client dies without a word, as when the link under it does.
        let killed = Command::new("pkill")
            .args(["-KILL", "-f", "--", &format!("-L {name} -C")])
            .status();
        assert!(killed.is_ok_and(|status| status.success()));
        assert!(until(&mut model, |model| shows(model, true)), "never lost");
        assert!(
            until(&mut model, |model| shows(model, false)),
            "never came back"
        );
        assert_eq!(model.muxes[0].retries, 0);
        assert!(model.tabs.iter().any(|tab| tab.group == Some(group)));

        // Reconnect while a retry waits out its backoff: the retry yields.
        Command::new("pkill")
            .args(["-KILL", "-f", "--", &format!("-L {name} -C")])
            .status()
            .unwrap();
        assert!(
            until(&mut model, |model| shows(model, true)),
            "never lost again"
        );
        let index = model
            .tabs
            .iter()
            .position(|tab| tab.group == Some(group))
            .unwrap();
        reconnect(&mut model, index);
        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline {
            delegate::poll(&mut model, 0.0, &mut Tx::default());
            thread::sleep(Duration::from_millis(20));
        }
        let out = server.run(&["list-clients"]).output().unwrap();
        let clients = String::from_utf8_lossy(&out.stdout).lines().count();
        assert_eq!(clients, 1, "one control client, not one per link");
    }

    #[test]
    fn a_server_id_names_it_here_or_on_a_host() {
        let (target, action) = parse_action(Program::Tmux, "attach/work@me@box:a").unwrap();
        assert_eq!(target.host.as_deref(), Some("me@box"));
        assert_eq!(target.socket.as_deref(), Some("work"));
        assert!(matches!(action, Action::Attach("a")));
        let (target, action) = parse_action(Program::Tmux, "new/work").unwrap();
        assert_eq!(
            (target.host, target.socket.as_deref()),
            (None, Some("work"))
        );
        assert!(matches!(action, Action::New));
        assert!(parse_action(Program::Tmux, "host/work").is_none());
        let (target, action) = parse_action(Program::Tmux, "new@::1").unwrap();
        assert_eq!(target.host.as_deref(), Some("::1"));
        assert!(matches!(action, Action::New));
        let (target, action) = parse_action(Program::Tmux, "attach@::1:a").unwrap();
        assert_eq!(target.host.as_deref(), Some("::1"));
        assert!(matches!(action, Action::Attach("a")));
    }

    #[test]
    fn a_profile_host_lists_in_the_menu_once_it_answers() {
        if sessions(&Target::local(Program::Tmux)).is_none() {
            eprintln!("tmux is not installed: skipped");
            return;
        }
        let mut model = crate::model::init();
        model.config.profiles.insert(
            "far".to_owned(),
            crate::settings::Profile {
                backend: "tmux".to_owned(),
                host: Some("rune-term-test.invalid".to_owned()),
                ..Default::default()
            },
        );
        let host = "tmux-new@rune-term-test.invalid";
        assert!(menu(&model, PopupMenu::new()).find(host).is_some());
        let started = std::time::Instant::now();
        while menu(&model, PopupMenu::new())
            .find("tmux-unreachable@rune-term-test.invalid")
            .is_none()
        {
            assert!(
                started.elapsed() < std::time::Duration::from_secs(15),
                "no answer"
            );
            thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    #[test]
    fn a_remote_attach_names_its_host_and_session() {
        let (target, action) = parse_action(Program::Rmux, "attach@me@box:a@b").unwrap();
        assert_eq!(target.host.as_deref(), Some("me@box"));
        assert!(matches!(action, Action::Attach("a@b")));
        let (target, action) = parse_action(Program::Tmux, "attach:a@b").unwrap();
        assert_eq!(target.host, None);
        assert!(matches!(action, Action::Attach("a@b")));
        assert!(parse_action(Program::Tmux, "unreachable@box").is_none());
    }

    #[test]
    fn a_host_connected_to_stays_in_the_menu_with_its_own_sessions() {
        let mut model = crate::model::init();
        assert!(menu_action(&mut model, "rmux-host"));
        model.name_prompt.as_mut().unwrap().edit.text = "a host".to_owned();
        submit_name(&mut model);
        assert!(model.name_prompt.as_ref().unwrap().error.is_some());
        model.name_prompt.as_mut().unwrap().edit.text = "rune-term-test.invalid".to_owned();
        submit_name(&mut model);
        assert!(model.name_prompt.is_none());
        let menu = menu(&model, PopupMenu::new());
        assert!(menu.find("rmux-new@rune-term-test.invalid").is_some());
        assert!(menu.find("rmux-named@rune-term-test.invalid").is_some());
    }

    #[test]
    fn a_blank_name_closes_the_prompt_and_starts_nothing() {
        let mut model = crate::model::init();
        ask_name(&mut model, Target::local(Program::Tmux));
        model.name_prompt.as_mut().unwrap().edit.text = "  ".to_owned();
        submit_name(&mut model);
        assert!(model.name_prompt.is_none());
        assert!(model.muxes.is_empty());
    }

    #[test]
    fn detaching_drops_the_tabs_and_leaves_the_session_running() {
        let Some((server, mut model, group)) = attached("detach") else {
            return;
        };
        assert!(until(&mut model, |model| model.tabs.len() == 2));
        let index = model.active;
        detach(&mut model, index, &mut Tx::default());
        assert_eq!(model.tabs.len(), 1);
        assert!(model.tab_groups.iter().all(|g| g.id != group));
        assert!(model.muxes.is_empty());
        let deadline = Instant::now() + Duration::from_secs(5);
        let attached_clients = || {
            server
                .run(&["list-clients"])
                .output()
                .map(|out| out.stdout.len())
                .unwrap_or(0)
        };
        while attached_clients() > 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(attached_clients(), 0, "the client did not detach");
        assert_eq!(sessions(&server.0).unwrap(), ["detach"]);
    }

    #[test]
    fn a_host_ssh_cannot_reach_says_why_in_the_window() {
        if sessions(&Target::local(Program::Tmux)).is_none() {
            eprintln!("tmux is not installed: skipped");
            return;
        }
        let mut model = crate::model::init();
        let target = Target {
            program: Program::Tmux,
            host: Some("rune-term-test.invalid".to_owned()),
            socket: None,
        };
        open_session(&mut model, &target, Session::New);
        assert!(
            until(&mut model, |model| !model.notices.is_empty()),
            "no notice"
        );
        let notice = &model.notices[0];
        assert!(
            notice.detail.contains("Could not resolve hostname"),
            "{notice:?}"
        );
        assert!(model.muxes.is_empty(), "a group that never attached stays");
    }

    #[test]
    fn a_dropped_link_greys_the_group_and_reconnects_into_its_tabs() {
        let Some((server, mut model, group)) = attached("dropped") else {
            return;
        };
        assert!(until(&mut model, |model| model.muxes[0].session.is_some()
            && model.tabs.len() == 2));
        let pane = crate::tabs::surface_of(&model.tabs[model.active]).unwrap();
        let out = server
            .run(&["list-clients", "-F", "#{client_pid}"])
            .output()
            .unwrap();
        let pid = String::from_utf8(out.stdout).unwrap();
        let killed = Command::new("kill")
            .args(["-9", pid.trim()])
            .status()
            .unwrap();
        assert!(killed.success());
        let lost = |model: &Model| model.tab_groups.iter().any(|g| g.id == group && g.lost);
        assert!(
            until(&mut model, |model| lost(model)),
            "the group did not grey out"
        );
        assert_eq!(model.tabs.len(), 2, "its tab stays");

        let index = model.active;
        reconnect(&mut model, index);
        assert!(!lost(&model));
        let surface = |model: &Model| crate::tabs::surface_of(&model.tabs[model.active]);
        model
            .terminal
            .get(pane)
            .unwrap()
            .surface
            .text("echo $((6*7))\r");
        assert!(
            until(&mut model, |model| screen(model, pane).contains("\n42")),
            "the answer did not come back: {}",
            screen(&mut model, pane)
        );
        assert_eq!(surface(&model), Some(pane), "the pane reconnected in place");
        assert_eq!(sessions(&server.0).unwrap(), ["dropped"]);
    }

    #[test]
    fn closing_a_pane_kills_it_and_its_last_pane_the_window() {
        let Some((server, mut model, group)) = attached("close-pane") else {
            return;
        };
        assert!(until(&mut model, |model| model.tabs.len() == 2));
        assert!(open_window(&model));
        assert!(until(&mut model, |model| model.tabs.len() == 3));
        assert!(split(&model, Axis::Horizontal));
        let panes = |model: &Model| {
            let tab = &model.tabs[model.active];
            crate::tabs::surfaces_of(&tab.root).len()
        };
        assert!(until(&mut model, |model| panes(model) == 2), "no split");
        let window = model.tabs[model.active].window;
        let count = || {
            let out = server
                .run(&["list-panes", "-s", "-t", "close-pane", "-F", "#{pane_id}"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).lines().count()
        };
        assert_eq!(count(), 3);

        crate::tabs::close_pane(&mut model, &mut Tx::default());
        assert!(
            until(&mut model, |model| panes(model) == 1),
            "the pane stayed"
        );
        assert_eq!(count(), 2, "tmux kept the pane");
        assert_eq!(model.tabs[model.active].window, window, "the tab stays");

        crate::tabs::close_pane(&mut model, &mut Tx::default());
        assert!(
            until(&mut model, |model| model.tabs.len() == 2),
            "the window's tab stayed"
        );
        assert!(model.tabs.iter().all(|tab| tab.window != window));
        assert!(model.tabs.iter().any(|tab| tab.group == Some(group)));
        assert_eq!(count(), 1);
        assert!(
            model.muxes[0].hidden.is_empty(),
            "it was killed, not hidden"
        );
    }

    #[test]
    fn closing_a_pane_that_runs_a_program_asks_first() {
        let Some((server, mut model, _group)) = attached("busy") else {
            return;
        };
        assert!(until(&mut model, |model| model.tabs.len() == 2));
        let pane = crate::tabs::surface_of(&model.tabs[model.active]).unwrap();
        model.terminal.get(pane).unwrap().surface.text("sleep 30\r");
        let current = || {
            let out = server
                .run(&[
                    "display-message",
                    "-p",
                    "-t",
                    "busy",
                    "#{pane_current_command}",
                ])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        assert!(until(&mut model, |_| current() == "sleep"), "{}", current());
        crate::tabs::close_pane(&mut model, &mut Tx::default());
        assert!(
            until(&mut model, |model| model.closing.is_some()),
            "it did not ask"
        );
        assert_eq!(model.closing.as_ref().unwrap().running, ["sleep"]);
        assert_eq!(model.tabs.len(), 2, "nothing closed while it asks");
        crate::closing::confirm(&mut model, &mut Tx::default());
        assert!(
            until(&mut model, |model| model.tabs.len() == 1),
            "Close kept the window"
        );
    }

    #[test]
    fn the_close_button_kills_a_window_unless_its_profile_detaches() {
        let Some((server, mut model, _group)) = attached("on-close") else {
            return;
        };
        assert!(until(&mut model, |model| model.tabs.len() == 2));
        let windows = || {
            let out = server
                .run(&["list-windows", "-t", "on-close", "-F", "#{window_id}"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).lines().count()
        };
        for _ in 0..2 {
            assert!(open_window(&model));
        }
        assert!(until(&mut model, |model| model.tabs.len() == 4));
        assert_eq!(windows(), 3);

        let index = model.active;
        crate::tabs::close_tab(&mut model, index, &mut Tx::default());
        assert!(
            until(&mut model, |model| model.tabs.len() == 3),
            "the tab stayed"
        );
        assert_eq!(windows(), 2, "the window was not killed");
        assert!(model.muxes[0].hidden.is_empty());

        model.config.profiles.insert(
            "keep".to_owned(),
            crate::settings::Profile {
                backend: "tmux".to_owned(),
                on_close: Some(crate::settings::OnClose::Detach),
                ..Default::default()
            },
        );
        model.muxes[0].profile = "keep".to_owned();
        let index = model
            .tabs
            .iter()
            .rposition(|tab| tab.window.is_some())
            .unwrap();
        model.active = index;
        crate::tabs::close_pane(&mut model, &mut Tx::default());
        assert_eq!(model.tabs.len(), 2, "Cmd+W hides the window");
        let index = model
            .tabs
            .iter()
            .position(|tab| tab.window.is_some())
            .unwrap();
        crate::tabs::close_tab(&mut model, index, &mut Tx::default());
        assert!(until(&mut model, |model| model.muxes[0].hidden.len() == 2));
        assert_eq!(windows(), 2, "a detached window keeps running");
    }

    #[test]
    fn a_new_session_window_does_not_steal_an_unrelated_active_tab() {
        let Some((_server, mut model, _group)) = attached("keep-active") else {
            return;
        };
        assert!(until(&mut model, |model| model
            .tabs
            .iter()
            .any(|tab| tab.window.is_some())));
        crate::tabs::open(&mut model);
        let active = model.active;
        let surface = crate::tabs::surface_of(&model.tabs[active]).expect("local tab");
        let before = model.tabs.len();
        model.active = model
            .tabs
            .iter()
            .position(|tab| tab.window.is_some())
            .expect("session tab");
        assert!(open_window(&model));
        assert!(until(&mut model, |model| model.tabs.len() > before));
        model.active =
            crate::tabs::tab_of_surface(&model, surface).expect("the local tab survived");
        sync_tabs(&mut model, 0);
        assert_eq!(
            model.active,
            crate::tabs::tab_of_surface(&model, surface).expect("the local tab survived"),
            "syncing the session kept the local tab active"
        );
    }

    #[test]
    fn a_restored_session_does_not_take_focus_on_its_first_listing() {
        let Some((_server, mut model, group)) = attached("restored") else {
            return;
        };
        assert!(until(&mut model, |model| model
            .muxes
            .iter()
            .any(|mux| !mux.windows.is_empty())));
        crate::tabs::open(&mut model);
        let local = model.active;
        let surface = crate::tabs::surface_of(&model.tabs[local]).expect("local tab");
        let index = model
            .muxes
            .iter()
            .position(|mux| mux.group == group)
            .expect("session");
        let windows = model.muxes[index].windows.clone();
        model.muxes[index].windows.clear();
        model.muxes[index].restored = true;
        follow(&mut model, index, windows, &mut Tx::default());
        assert_eq!(
            model.active,
            crate::tabs::tab_of_surface(&model, surface).expect("the local tab survived"),
            "the reattached session kept the handover-selected tab"
        );
    }

    #[test]
    fn closing_a_window_kills_it_and_keeps_the_rest() {
        let Some((server, mut model, group)) = attached("kill") else {
            return;
        };
        assert!(until(&mut model, |model| model.tabs.len() == 2));
        assert!(open_window(&model));
        assert!(until(&mut model, |model| model.tabs.len() == 3));
        let index = model.active;
        let window = model.tabs[index].window;
        crate::tabs::kill_window(&mut model, index, &mut Tx::default());
        assert!(
            until(&mut model, |model| model.tabs.len() == 2),
            "the killed window kept its tab"
        );
        assert!(model.tabs.iter().all(|tab| tab.window != window));
        assert!(model.tabs.iter().any(|tab| tab.group == Some(group)));
        assert!(
            model.muxes[0].hidden.is_empty(),
            "a killed window is not hidden"
        );
        assert_eq!(sessions(&server.0).unwrap(), ["kill"]);
    }
}
