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
use std::time::{Duration, Instant};

use rune::{PopupItem, PopupMenu, Tx};
use term_mux::tmux::{self, Update, Window};
use term_mux::Layout;
use term_vt::{Surface, SurfaceDesc, SurfaceId};

use crate::chrome::{Leaf, LeafId, Node, Tab, TabGroup, TabGroupId};
use crate::closing::Close;
use crate::delegate::{self, Shared};
use crate::model::{Model, PaneProgram};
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

/// A fresh group id for a group the strip makes itself.
pub(crate) fn next_group_id() -> TabGroupId {
    TabGroupId(NEXT_GROUP.fetch_add(1, Ordering::Relaxed))
}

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

    /// The transport this link speaks.
    pub fn transport(&self) -> crate::settings::Transport {
        match self {
            Via::Pipes => crate::settings::Transport::Ssh,
            Via::Agent(_) => crate::settings::Transport::Agent,
        }
    }
}

/// One pane's program text: its OSC title and its OSC 7501 records, kept by
/// the multiplexer's pane id so they survive the pane's surface being
/// recreated, and written to the session snapshot on exit.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct PaneText {
    /// The multiplexer's pane id.
    pub pane: u32,
    /// The pane's OSC 0/2 title.
    #[serde(default)]
    pub title: String,
    /// The pane's root OSC 7501 record.
    #[serde(default)]
    pub status: Option<crate::chrome::TabStatus>,
    /// The pane's latest nested record: its id and its status.
    #[serde(default)]
    pub nested: Option<(String, crate::chrome::TabStatus)>,
}

/// A pane's program text, keyed by its pane id so it survives the surface.
fn pane_text(
    terminal: &rune_term_core::terminal::Terminal,
    programs: &HashMap<SurfaceId, PaneProgram>,
    pane: u32,
    id: SurfaceId,
) -> Option<PaneText> {
    let title = terminal
        .get(id)
        .map(|host| host.title.clone())
        .unwrap_or_default();
    PaneText::new(pane, title, programs.get(&id))
}

impl PaneText {
    /// The text to keep for `pane`: its title and what `program` reported, or
    /// None when there is nothing to show.
    fn new(pane: u32, title: String, program: Option<&PaneProgram>) -> Option<Self> {
        let status = program.and_then(|program| program.status.clone());
        let nested = program.and_then(|program| program.nested.clone());
        if title.is_empty() && status.is_none() && nested.is_none() {
            return None;
        }
        Some(Self {
            pane,
            title,
            status,
            nested,
        })
    }

    /// The program records to replay into a recreated surface.
    fn into_program(self) -> PaneProgram {
        PaneProgram {
            status: self.status,
            nested: self.nested,
            ..PaneProgram::default()
        }
    }
}

fn stash_text(mux: &mut Mux, pane: u32, text: Option<PaneText>) {
    if let Some(text) = text {
        mux.saved_text.insert(pane, text);
    } else {
        mux.saved_text.remove(&pane);
    }
}

pub(crate) struct Mux {
    pub group: TabGroupId,
    target: Target,
    via: Via,
    /// The multiplexer arguments the group was opened with, for a retry.
    args: Vec<String>,
    /// Reconnections tried since the link was last lost; each waits longer.
    retries: u32,
    /// The session's name once the multiplexer reports it.
    session: Option<String>,
    /// Where the group's tab block sat before the restart, until the strip
    /// settles.
    saved_index: Option<usize>,
    /// Its block has not been placed yet; the strip settles when it is.
    settling: bool,
    /// The group window whose tab was active, until it exists again.
    saved_active: Option<u32>,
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
    /// Each pane's title and status records, keyed by the multiplexer's pane
    /// id so they survive the pane's surface being recreated.
    saved_text: HashMap<u32, PaneText>,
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
    /// Options already reported as wrong on this link.
    warned: BTreeSet<String>,
    /// A new-window command we sent and no listing has answered yet.
    new_window_pending: bool,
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
            // A group's tabs live in the window attached to it.
            let window = model.window_of_group(mux.group)?;
            let index = model
                .window(window)?
                .tabs
                .iter()
                .position(|tab| tab.group == Some(mux.group))
                .unwrap_or(usize::MAX);
            let transport = match &mux.via {
                Via::Pipes => "ssh",
                Via::Agent(_) => "agent",
            };
            let panes = mux.panes.lock().expect("panes");
            let mut modes: HashMap<u32, (u32, u8)> = mux.saved_modes.clone();
            for pane in mux.surfaces.keys() {
                if let Some(surface) = panes.live.get(pane) {
                    modes.insert(*pane, surface.input_modes());
                }
            }
            drop(panes);
            let modes = modes
                .into_iter()
                .map(
                    |(pane, (mode, kitty))| crate::session_state::SavedPaneModes {
                        pane,
                        mode,
                        kitty,
                    },
                )
                .collect();
            let mut texts: HashMap<u32, PaneText> = mux.saved_text.clone();
            for (&pane, &id) in mux.surfaces.iter() {
                let title = model
                    .terminal
                    .get(id)
                    .map(|host| host.title.clone())
                    .unwrap_or_default();
                match PaneText::new(pane, title, model.pane_program.get(&id)) {
                    Some(text) => {
                        texts.insert(pane, text);
                    }
                    None => {
                        texts.remove(&pane);
                    }
                }
            }
            let texts = texts.into_values().collect();
            let active = model.shared.active_surface().and_then(|surface| {
                model
                    .window(window)?
                    .tabs
                    .iter()
                    .find(|tab| {
                        tab.group == Some(mux.group)
                            && crate::tabs::surfaces_of(&tab.root).contains(&surface)
                    })
                    .and_then(|tab| tab.window)
            });
            let collapsed = model
                .window(window)?
                .tab_groups
                .iter()
                .find(|group| group.id == mux.group)
                .is_some_and(|group| group.collapsed);
            Some(crate::session_state::SavedSession {
                program: mux.target.program.name().to_owned(),
                host: mux.target.host.clone(),
                socket: mux.target.socket.clone(),
                session: Some(session),
                transport: transport.to_owned(),
                index,
                collapsed,
                modes,
                texts,
                ssh: mux.target.ssh.clone(),
                profile: Some(mux.profile.clone()),
                hidden: mux.hidden.iter().copied().collect(),
                active,
            })
        })
        .collect()
}

/// The strip's folded state, which the multiplexer does not report: a
/// reattached group takes back the one it was saved with.
#[cfg(feature = "pty")]
fn restore_collapsed(model: &mut Model, group: TabGroupId, collapsed: bool) {
    if !collapsed {
        return;
    }
    for window in model.windows.values_mut() {
        if let Some(found) = window.tab_groups.iter_mut().find(|g| g.id == group) {
            found.collapsed = true;
            break;
        }
    }
}

#[cfg(feature = "pty")]
/// Attach the sessions the previous instance had open. One that fails stays
/// saved, so a later launch can retry it.
pub(crate) fn restore_saved(model: &mut Model) {
    let window = 0;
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
            ssh: saved.ssh.clone(),
        };
        let via = match saved.transport.as_str() {
            "agent" => Via::Agent(agent::Shared::default()),
            _ => Via::Pipes,
        };
        match attach_via(
            model,
            window,
            &target,
            via,
            &session_args(Session::Attach(&session)),
            None,
        ) {
            Ok(group) => {
                if let Some(mux) = model.muxes.iter_mut().find(|mux| mux.group == group) {
                    mux.restored = true;
                    if let Some(profile) = saved.profile.clone() {
                        mux.profile = profile;
                    }
                    // Their tabs are not rebuilt at all, as when they were hidden.
                    mux.hidden = saved.hidden.iter().copied().collect();
                    mux.saved_active = saved.active;
                    mux.saved_index = (saved.index != usize::MAX).then_some(saved.index);
                    mux.settling = true;
                    mux.saved_modes = saved
                        .modes
                        .iter()
                        .map(|pane| (pane.pane, (pane.mode, pane.kitty)))
                        .collect();
                    mux.saved_text = saved
                        .texts
                        .iter()
                        .map(|text| (text.pane, text.clone()))
                        .collect();
                    // A tab shows while tmux answers, and the first listing
                    // takes it over.
                    placeholder(model, group, &target.label(&session));
                }
                restore_collapsed(model, group, saved.collapsed);
            }
            Err(err) => {
                let title = format!(
                    "Could not reattach {} session {session}",
                    target.program.name()
                );
                notify(model, window, title, err.to_string());
                failed.push(saved);
            }
        }
    }
    if !failed.is_empty() {
        crate::session_state::save(&failed);
    }
    crate::session_state::finish();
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
    let active = model.active(0);
    if let Some(tab) = model.window_mut(0).and_then(|w| w.tabs.get_mut(active)) {
        tab.profile = name.clone();
    }
    *queued = None;
    drop(queued);
    crate::tabs::apply_active_profile(model, 0);
}

/// Logged, and shown in the window until closed.
fn notify(model: &mut Model, window: crate::model::WindowId, title: String, detail: String) {
    note(
        model,
        window,
        crate::chrome::Notice {
            title,
            detail,
            source: None,
            group: None,
            retry: None,
        },
    );
}

/// A notice the caller shaped: logged, and shown in the window until closed.
fn note(model: &mut Model, window: crate::model::WindowId, notice: crate::chrome::Notice) {
    eprintln!("rune-term: {}: {}", notice.title, notice.detail);
    if let Some(w) = model.window_mut(window) {
        w.notices.push(notice);
    }
}

pub(crate) fn attach_queued(model: &mut Model) {
    let window = 0;
    match QUEUED.lock().expect("tmux").take() {
        Some(Queued::Session(target, via, args)) => {
            let transport = via.transport();
            if let Err(err) = attach_via(model, window, &target, via, &args, None) {
                let title = format!("Could not start {}", target.program.name());
                note(
                    model,
                    window,
                    crate::chrome::Notice {
                        title,
                        detail: err.to_string(),
                        source: None,
                        group: None,
                        retry: Some(crate::chrome::Retry {
                            target,
                            args,
                            profile: None,
                            transport,
                        }),
                    },
                );
            }
        }
        Some(Queued::Profile(name)) => {
            open_profile(model, window, &name);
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
            ssh: Vec::new(),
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
/// A profile that says nothing of its own takes the host's defaults.
fn profile_target(
    profile: &crate::settings::Profile,
    host: Option<&crate::settings::HostConfig>,
) -> Option<(Target, Option<String>)> {
    let program = Program::from_name(profile.backend.trim())?;
    let non_empty = |field: &Option<String>| {
        field
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let ssh = match profile.ssh.is_empty() {
        true => host.map(|host| host.ssh.to_args()).unwrap_or_default(),
        false => profile.ssh.to_args(),
    };
    let target = Target {
        program,
        host: non_empty(&profile.host),
        socket: non_empty(&profile.server).or_else(|| {
            host.and_then(|host| host.mux(program.name()))
                .and_then(|mux| mux.socket.clone())
        }),
        ssh,
    };
    Some((target, non_empty(&profile.session)))
}

/// The program a connected host starts with: the default profile's backend
/// when it is a session, else tmux.
fn default_program(model: &Model) -> Program {
    model
        .config
        .profile(model.config.default_profile_name())
        .and_then(|profile| Program::from_name(profile.backend.trim()))
        .unwrap_or(Program::Tmux)
}

/// A profile whose backend is tmux or rmux: its session, here or on its host.
/// False for any other backend.
pub(crate) fn open_profile(model: &mut Model, window: crate::model::WindowId, name: &str) -> bool {
    let Some(profile) = model.config.profile(name) else {
        return false;
    };
    let via = Via::of(profile.transport);
    let transport = profile.transport;
    let host = model.config.host(profile.host.as_deref());
    let Some((target, session)) = profile_target(profile, host) else {
        return false;
    };
    let session = match &session {
        Some(session) => Session::Named(session),
        None => Session::New,
    };
    let args = session_args(session);
    match attach_via(model, window, &target, via, &args, Some(name)) {
        Ok(group) => {
            if let Some(mux) = model.muxes.iter_mut().find(|mux| mux.group == group) {
                mux.profile = name.to_owned();
            }
        }
        Err(err) => {
            let title = format!("Could not start {}", target.program.name());
            note(
                model,
                window,
                crate::chrome::Notice {
                    title,
                    detail: err.to_string(),
                    source: None,
                    group: None,
                    retry: Some(crate::chrome::Retry {
                        target,
                        args,
                        profile: Some(name.to_owned()),
                        transport,
                    }),
                },
            );
        }
    }
    true
}

/// From the menu. The session's windows arrive as tabs once tmux lists them.
pub(crate) fn open_session(
    model: &mut Model,
    window: crate::model::WindowId,
    target: &Target,
    session: Session,
) {
    let via = model
        .config
        .host(target.host.as_deref())
        .map(|host| Via::of(host.transport))
        .unwrap_or(Via::Pipes);
    let args = session_args(session);
    if let Err(err) = attach_via(model, window, target, via, &args, None) {
        let title = format!("Could not start {}", target.program.name());
        note(
            model,
            window,
            crate::chrome::Notice {
                title,
                detail: err.to_string(),
                source: None,
                group: None,
                retry: Some(crate::chrome::Retry {
                    target: target.clone(),
                    args,
                    profile: None,
                    transport: crate::settings::Transport::Ssh,
                }),
            },
        );
    }
}

pub(crate) fn ask_name(model: &mut Model, window: crate::model::WindowId, target: Target) {
    if let Some(w) = model.window_mut(window) {
        w.name_prompt = Some(NamePrompt::new(Naming::Session(target), ""));
    }
}

/// The prompt to save the tab's group as a profile, named for its session.
pub(crate) fn ask_profile_name(model: &mut Model, window: crate::model::WindowId, index: usize) {
    let Some((mux, _)) = window_of(model, window, index) else {
        return;
    };
    let (group, name) = {
        let mux = &model.muxes[mux];
        (
            mux.group,
            mux.target
                .label(mux.session.as_deref().unwrap_or(mux.target.program.name())),
        )
    };
    if let Some(w) = model.window_mut(window) {
        w.name_prompt = Some(NamePrompt::new(Naming::Profile(group), &name));
    }
}

/// The name the prompt holds. An empty session name starts nothing; a refused
/// profile name keeps the prompt open with the reason.
pub(crate) fn submit_name(model: &mut Model, window: crate::model::WindowId) {
    let Some(prompt) = model.window_mut(window).and_then(|w| w.name_prompt.take()) else {
        return;
    };
    let name = prompt.edit.text.trim().to_owned();
    match &prompt.naming {
        Naming::Session(target) => {
            if !name.is_empty() {
                open_session(model, window, target, Session::Named(&name));
            }
        }
        Naming::Host(program) => {
            if name.is_empty() {
                return;
            }
            if name.contains(char::is_whitespace) {
                if let Some(w) = model.window_mut(window) {
                    w.name_prompt = Some(NamePrompt {
                        error: Some(format!("'{name}' cannot name a host")),
                        ..prompt
                    });
                }
                return;
            }
            let target = Target {
                program: *program,
                host: Some(name),
                socket: None,
                ssh: Vec::new(),
            };
            if !model.hosts.contains(&target) {
                model.hosts.push(target.clone());
            }
            open_session(model, window, &target, Session::New);
        }
        Naming::Profile(group) => {
            if let Err(err) = save_profile(model, *group, &name) {
                if let Some(w) = model.window_mut(window) {
                    w.name_prompt = Some(NamePrompt {
                        error: Some(err),
                        ..prompt
                    });
                }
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

/// Whether a link keeps one shared ssh: the profile's word, else the host's,
/// else yes.
fn share_ssh(
    config: &crate::settings::ConfigFile,
    profile: Option<&str>,
    target: &Target,
) -> bool {
    profile
        .and_then(|name| config.profile(name))
        .and_then(|profile| profile.master)
        .or_else(|| config.host(target.host.as_deref()).map(|host| host.master))
        .unwrap_or(true)
}

fn attach_via(
    model: &mut Model,
    window: crate::model::WindowId,
    target: &Target,
    via: Via,
    args: &[String],
    profile: Option<&str>,
) -> io::Result<TabGroupId> {
    let group = TabGroupId(NEXT_GROUP.fetch_add(1, Ordering::Relaxed));
    let panes = Arc::new(Mutex::new(Panes::default()));
    let share = share_ssh(&model.config, profile, target);
    let input = link(
        &model.shared,
        target,
        &via,
        args,
        group,
        &panes,
        share,
        Duration::ZERO,
    )?;
    if matches!(target.program, Program::Tmux | Program::Rmux) {
        // allow-passthrough and the other options the attach depends on are
        // set by the control client itself, ahead of its show-options asks.
        let helper = crate::settings::BROWSER_HELPER;
        let _ = input.send(format!("set-environment -g BROWSER {helper}\n").into_bytes());
        // ssh and an already-running server both miss the COLORTERM a local
        // pane gets, and the panes' programs read it there.
        let _ = input.send(b"set-environment -g COLORTERM truecolor\n".to_vec());
    }
    model
        .window_mut(window)
        .expect("a window")
        .tab_groups
        .push(TabGroup {
            id: group,
            label: target.label(target.program.name()),
            collapsed: false,
            lost: false,
        });
    model.muxes.push(Mux {
        group,
        target: target.clone(),
        via,
        args: args.to_vec(),
        retries: 0,
        session: None,
        saved_index: None,
        settling: false,
        saved_active: None,
        profile: model.config.default_profile_name().to_owned(),
        input,
        panes,
        windows: Vec::new(),
        restored: false,
        saved_modes: HashMap::new(),
        saved_text: HashMap::new(),
        surfaces: HashMap::new(),
        hidden: BTreeSet::new(),
        slot: None,
        reported: None,
        selected: None,
        resized: None,
        basis: HashMap::new(),
        sent: HashMap::new(),
        warned: BTreeSet::new(),
        new_window_pending: false,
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
    share: bool,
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
            let client = match agent::connect(&target, &roam, &args, share) {
                Ok(client) => client,
                Err(_) if !agent::current(&roam, link) => return,
                Err(why) => return shared.push_mux_lost(group, why),
            };
            if !agent::current(&roam, link) {
                return;
            }
            // The master's forwarded agent, for panes started from now on.
            #[cfg(unix)]
            if share {
                if let Some(sock) = agent::auth_sock(&target) {
                    let value = format!("\"{}\"", sock.replace('"', "\\\""));
                    let _ = input
                        .send(format!("set-environment -g SSH_AUTH_SOCK {value}\n").into_bytes());
                }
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
    client.request_options();
    let commands = client.take_commands();
    if !commands.is_empty() {
        let _ = input.send(commands.into_bytes());
    }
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
    let window = model.window_of_group(group).unwrap_or(0);
    let Some(index) = model.muxes.iter().position(|mux| mux.group == group) else {
        return false;
    };
    if model.muxes[index].retries > 0 {
        model.muxes[index].retries = 0;
        set_lost(model, group, false);
        if let Some(w) = model.window_mut(window) {
            w.notices.retain(|notice| notice.group != Some(group));
        }
    }
    match update {
        Update::Output { .. } => false,
        Update::Session(name) => {
            model.muxes[index].session = Some(name);
            relabel_groups(model);
            true
        }
        Update::Windows(windows) => {
            follow(model, index, windows, tx);
            true
        }
        Update::Option { name, value } => {
            check_option(model, index, &name, value.as_deref());
            false
        }
        Update::Exit(reason) => {
            if let Some(reason) = reason {
                let title = model.muxes[index].target.program.name().to_owned();
                notify(model, window, title, reason);
            }
            end(model, index, tx);
            true
        }
    }
}

/// Report a server option this attach depends on once per link, as a notice.
/// `value` is None when the server did not know the option at all.
fn check_option(model: &mut Model, index: usize, name: &str, value: Option<&str>) {
    let window = model.window_of_group(model.muxes[index].group).unwrap_or(0);
    let mux = &mut model.muxes[index];
    if !mux.warned.insert(name.to_owned()) {
        return;
    }
    let program = mux.target.program.name();
    let detail = match (name, value) {
        ("allow-passthrough", Some("on")) | ("focus-events", Some("on")) => return,
        ("set-clipboard", v) if v != Some("off") => return,
        (name, None) => format!(
            "{program} did not answer for `{name}`; it may be too old. \
             Pane escape sequences may not reach rune-term."
        ),
        ("allow-passthrough", _) => {
            "allow-passthrough is still not on after rune-term set it: OSC \
             sequences from panes (program status, resume records) do not \
             reach rune-term"
                .to_owned()
        }
        ("focus-events", _) => "focus-events is still not on after rune-term set it: panes do \
             not see focus in/out, so a program does not re-send its title \
             when its tab is selected"
            .to_owned(),
        ("set-clipboard", _) => "set-clipboard is still off after rune-term set it: OSC 52 \
             clipboard writes from panes do not reach the system clipboard"
            .to_owned(),
        _ => return,
    };
    // No group on the notice: a group would offer a Reconnect action, and
    // reconnecting does not fix a server option.
    notify(model, window, format!("{program} option `{name}`"), detail);
}

/// Mark a group's link up or down in the one place that owns the flag, so the
/// strip's greyed state and the retry count cannot disagree.
fn set_lost(model: &mut Model, group: TabGroupId, lost: bool) {
    for window in model.window_ids() {
        if let Some(entry) = model
            .window_mut(window)
            .and_then(|w| w.tab_groups.iter_mut().find(|entry| entry.id == group))
        {
            entry.lost = lost;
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
    let had: HashSet<u32> = model.muxes[index].windows.iter().map(|w| w.id).collect();
    let was = current(&model.muxes[index].windows);
    let first = model.muxes[index].windows.is_empty() && !model.muxes[index].restored;
    let on_group = model
        .window_of_group(group)
        .and_then(|window| model.active_tab(window))
        .is_some_and(|tab| tab.group == Some(group));
    let mux = &mut model.muxes[index];
    let pending = std::mem::take(&mut mux.new_window_pending);
    mux.hidden
        .retain(|id| windows.iter().any(|window| window.id == *id));
    keep_basis(mux, &windows);
    mux.windows = windows;
    let now = current(&mux.windows);
    // A window we asked for lands on its tab even when the listing's active
    // flag lags a notification behind, so cmd+T always brings the new tab.
    let asked = pending
        .then(|| {
            mux.windows
                .iter()
                .find(|w| !had.contains(&w.id))
                .map(|w| (w.id, w.active_pane))
        })
        .flatten();
    mux.selected = now;
    sync_tabs(model, index);
    if model.window_ids().into_iter().all(|window| {
        model
            .window(window)
            .is_none_or(|window| window.tabs.is_empty())
    }) {
        tx.close_window();
        return;
    }
    let target = asked.or(now);
    let Some(at) = model.window_of_group(group) else {
        return;
    };
    if (first || on_group) && (now != was || asked.is_some()) {
        if let Some(landing) = target.and_then(|(window, _)| tab_of(model, at, group, window)) {
            if model.active(at) != landing {
                model.set_active(at, landing);
                // The new tab can be off-screen in the strip; bring it into
                // view, as a tab the user clicked is.
                tx.scroll_into_view_in("tabs", format!("tab-{landing}"));
                crate::tabs::clear_bell(model, at, landing);
            }
        }
    }
    crate::tabs::show_active(model, at);
    if model
        .active_tab(at)
        .is_some_and(|tab| tab.group == Some(group))
    {
        crate::tabs::focus_active(model, at, tx);
    }
}

fn current(windows: &[Window]) -> Option<(u32, u32)> {
    windows
        .iter()
        .find(|window| window.active)
        .map(|window| (window.id, window.active_pane))
}

fn tab_of(
    model: &Model,
    at: crate::model::WindowId,
    group: TabGroupId,
    window: u32,
) -> Option<usize> {
    model
        .window(at)?
        .tabs
        .iter()
        .position(|tab| tab.group == Some(group) && tab.window == Some(window))
}

/// One tab per shown window, each tree rebuilt from tmux's layout. The
/// selected tab stays selected when tabs before it come or go.
/// A tab that stands in for a restored group until its listing arrives.
fn placeholder(model: &mut Model, group: TabGroupId, label: &str) {
    let window = model.window_of_group(group).unwrap_or(0);
    let (cols, rows) = model
        .window(window)
        .and_then(|w| w.tabs.get(w.active))
        .and_then(crate::tabs::surface_of)
        .and_then(|id| model.terminal.get(id))
        .map(|host| (host.cols.max(1), host.rows.max(1)))
        .unwrap_or((80, 24));
    let desc = term_vt::SurfaceDesc {
        cols,
        rows,
        ..term_vt::SurfaceDesc::default()
    };
    let (leaf, mark) = crate::tabs::next_ids(model);
    let surface = crate::delegate::open_bare(model, mark, cols, rows, &desc);
    let id = surface.id();
    let profile = model
        .muxes
        .iter()
        .find(|mux| mux.group == group)
        .map(|mux| mux.profile.clone())
        .unwrap_or_default();
    if let Some(window) = model.window_mut(window) {
        window.tabs.push(Tab {
            title: label.to_owned(),
            profile,
            root: Node::Leaf(Leaf {
                id: LeafId(leaf),
                surface: id,
                mark,
                cols,
                rows,
            }),
            focused: LeafId(leaf),
            group: Some(group),
            window: None,
            window_name: None,
            fit: None,
            status: None,
            mru: Some(id),
        });
    }
}

/// Puts restored tabs in the strip order they had, once their blocks exist:
/// a group's tabs by its saved index plus their offset, a local tab by its own
/// index. Stable, so tabs with no key keep their order at the end.
fn settle_restore(model: &mut Model, at: crate::model::WindowId) {
    let Some(window) = model.window(at) else {
        return;
    };
    let mut offsets: HashMap<TabGroupId, usize> = HashMap::new();
    let mut keyed: Vec<(Option<usize>, Tab)> = Vec::with_capacity(window.tabs.len());
    let mut any = false;
    for tab in &window.tabs {
        let offset = tab.group.map(|group| {
            let offset = *offsets.entry(group).or_default();
            offsets.insert(group, offset + 1);
            offset
        });
        let key = match (tab.group, offset) {
            (Some(group), Some(offset)) => model
                .muxes
                .iter()
                .find(|mux| mux.group == group)
                .and_then(|mux| mux.saved_index)
                .map(|base| base + offset),
            _ => crate::tabs::surface_of(tab).and_then(|surface| {
                window
                    .restore
                    .iter()
                    .find(|(known, _)| *known == surface)
                    .map(|(_, index)| *index)
            }),
        };
        any |= key.is_some();
        keyed.push((key, tab.clone()));
    }
    if !any {
        return;
    }
    let active = window
        .tabs
        .get(window.active)
        .and_then(crate::tabs::surface_of);
    keyed.sort_by_key(|(key, _)| key.unwrap_or(usize::MAX));
    let tabs: Vec<Tab> = keyed.into_iter().map(|(_, tab)| tab).collect();
    let position = active.and_then(|surface| {
        tabs.iter()
            .position(|tab| crate::tabs::surface_of(tab) == Some(surface))
    });
    if let Some(window) = model.window_mut(at) {
        window.tabs = tabs;
        if let Some(position) = position {
            window.active = position;
        }
    }
    if model.muxes.iter().all(|mux| !mux.settling) {
        clear_restore_keys(model);
    }
}

/// The saved indices are no longer true once every block has settled.
fn clear_restore_keys(model: &mut Model) {
    for window in model.windows.values_mut() {
        window.restore.clear();
    }
    for mux in &mut model.muxes {
        mux.saved_index = None;
    }
}

fn sync_tabs(model: &mut Model, index: usize) {
    let group = model.muxes[index].group;
    // A mux group's windows are mirrored into the window attached to it.
    let Some(at) = model.window_of_group(group) else {
        return;
    };
    let shown = model.active_tab(at);
    let active_surface = shown.as_ref().and_then(crate::tabs::surface_of);
    let selected = shown.as_ref().map(|tab| {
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
    if let Some(window) = model.window_mut(at) {
        window.tabs.retain(|tab| {
            // A placeholder has no window yet; the first listing takes it.
            tab.group != Some(group)
                || tab.window.is_none()
                || shown.iter().any(|window| Some(window.id) == tab.window)
        });
    }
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
    crate::closing::forget(model, |close| match close {
        Close::Hide { group: had, window } | Close::SessionWindow { group: had, window } => {
            had == group && !shown.iter().any(|one| one.id == window)
        }
        Close::SessionPane { group: had, pane } => had == group && !wanted.contains(&pane),
        Close::Pane(_) | Close::Tab(_) => false,
    });
    let mut leaves = HashMap::new();
    let window_tabs: Vec<Tab> = model
        .window(at)
        .map(|window| {
            window
                .tabs
                .iter()
                .filter(|tab| tab.group == Some(group))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    for tab in &window_tabs {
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
        match tab_of(model, at, group, window.id) {
            Some(index) => {
                let tab = &mut model.window_mut(at).expect("a window").tabs[index];
                if tab.window != Some(window.id) {
                    // A different tmux window is a different shell's status.
                    tab.status = None;
                }
                tab.window = Some(window.id);
                tab.window_name = Some(window.name.clone());
                tab.root = root;
                tab.focused = focused;
            }
            None => {
                let standby = model.window(at).and_then(|window| {
                    window
                        .tabs
                        .iter()
                        .position(|tab| tab.group == Some(group) && tab.window.is_none())
                });
                if let Some(position) = standby {
                    let profile = model.muxes[index].profile.clone();
                    let old = model.window_mut(at).and_then(|state| {
                        let tab = state.tabs.get_mut(position)?;
                        Some(std::mem::replace(
                            tab,
                            Tab {
                                title: String::new(),
                                profile,
                                root,
                                focused,
                                group: Some(group),
                                window: Some(window.id),
                                window_name: Some(window.name.clone()),
                                fit: None,
                                status: None,
                                mru: None,
                            },
                        ))
                    });
                    if let Some(old) = old {
                        for surface in crate::tabs::surfaces_of(&old.root) {
                            model.shared.forget(surface);
                            model.terminal.remove(surface);
                        }
                    }
                    continue;
                }
                let position = {
                    let window = model.window(at).expect("a window");
                    window
                        .tabs
                        .iter()
                        .rposition(|tab| tab.group == Some(group))
                        .map_or(window.tabs.len(), |last| last + 1)
                };
                let profile = model.muxes[index].profile.clone();
                model.window_mut(at).expect("a window").tabs.insert(
                    position,
                    Tab {
                        title: String::new(),
                        profile,
                        root,
                        focused,
                        group: Some(group),
                        window: Some(window.id),
                        window_name: Some(window.name.clone()),
                        fit: None,
                        status: None,
                        mru: None,
                    },
                );
            }
        }
    }
    // The block is in; put every restored tab back in the strip order it had.
    if std::mem::take(&mut model.muxes[index].settling) {
        settle_restore(model, at);
    }
    // A rebuilt tab takes its title and status from what its panes last
    // reported: the surfaces may be fresh ones, but open_pane restored their
    // text by pane id.
    let followed: Vec<SurfaceId> = model
        .window(at)
        .map(|window| {
            window
                .tabs
                .iter()
                .filter(|tab| tab.group == Some(group))
                .filter_map(crate::tabs::surface_of)
                .collect()
        })
        .unwrap_or_default();
    for surface in followed {
        crate::tabs::follow_pane(model, surface);
        crate::tabs::refresh_status(model, surface);
    }
    let found = selected.and_then(|(group, window, surface)| {
        model.window(at)?.tabs.iter().position(|tab| match window {
            Some(_) => tab.group == group && tab.window == window,
            None => crate::tabs::surfaces_of(&tab.root).first().copied() == surface,
        })
    });
    let found = found
        .or_else(|| active_surface.and_then(|surface| crate::tabs::tab_of_surface(model, surface)))
        .unwrap_or_else(|| {
            let count = model.window(at).map_or(1, |w| w.tabs.len()).max(1);
            model.active(at).min(count - 1)
        });
    // A restored group comes back on the window that was active there; it is
    // taken once its tab exists.
    let restored_active = model.muxes[index].saved_active.and_then(|window| {
        model
            .window(at)?
            .tabs
            .iter()
            .position(|tab| tab.group == Some(group) && tab.window == Some(window))
    });
    match restored_active {
        Some(position) => {
            model.muxes[index].saved_active = None;
            model.set_active(at, position);
            // The strip may have scrolled past the restored tab; the next
            // poll brings it into view, as a vertical-list selection does.
            if let Some(window) = model.window_mut(at) {
                window.reveal_active = true;
            }
        }
        None => model.set_active(at, found),
    }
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
    let profile = model.muxes[index].profile.clone();
    let surface = delegate::open_bare(model, mark, cols, rows, &desc);
    let id = surface.id();
    // The palette is the pane's default foreground and background, what the
    // grid reports for them; its answers to the program stay off below.
    delegate::set_query_palette(model, &surface, &profile);
    // The pane's input crosses the multiplexer, whose remote end may not
    // pass kitty `CSI u` through: ctrl chords keep their legacy C0 bytes.
    surface.set_legacy_ctrl(true);
    // The multiplexer is the pane's terminal and already answers DA, color
    // and the other queries; a second answer here reaches the program as
    // extra input, and the shell echoes whichever copy it does not read.
    surface.set_answers_off(true);
    let mux = &mut model.muxes[index];
    // A fresh surface starts from the pane's last known modes: a reattach
    // does not replay the escapes that set them, and a re-shown window's
    // panes kept running with theirs.
    let saved = mux.saved_modes.remove(&pane);
    let saved_text = mux.saved_text.remove(&pane);
    model.shared.route_to_mux(id, mux.input.clone(), pane);
    let mut panes = mux.panes.lock().expect("panes");
    // Modes before the capture: a program on the alternate screen handed its
    // cells over on that screen, so the switch comes first or ?1049h clears
    // what was just written (the same order as open_adopted).
    if let Some((mode, kitty)) = saved {
        surface.restore_input_modes(mode, kitty);
    }
    if let Some(early) = panes.early.remove(&pane) {
        surface.inject_output(&early);
        model.shared.raise(id);
    }
    panes.live.insert(pane, surface);
    panes.sizes.insert(pane, (cols, rows));
    drop(panes);
    mux.surfaces.insert(pane, id);
    // The pane's program text comes back with its pane id: the tab it belongs
    // to is labelled with what the program last reported.
    if let Some(text) = saved_text {
        let title = text.title.clone();
        if !title.is_empty() {
            if let Some(host) = model.terminal.get_mut(id) {
                host.title = title;
            }
        }
        let program = text.into_program();
        if program.status.is_some() || program.nested.is_some() {
            model.pane_program.insert(id, program);
        }
        crate::tabs::follow_pane(model, id);
        crate::tabs::refresh_status(model, id);
    }
    id
}

fn release(model: &mut Model, index: usize, pane: u32, id: SurfaceId) {
    crate::closing::forget(model, |close| {
        matches!(close, Close::Pane(had) | Close::Tab(had) if had == id)
    });
    let mux = &mut model.muxes[index];
    {
        let mut held = mux.panes.lock().expect("panes");
        held.live.remove(&pane);
        held.sizes.remove(&pane);
    }
    // tmux reuses pane ids; a new pane must not inherit the dead one's modes.
    mux.saved_modes.remove(&pane);
    // The pane's program text stays with its pane id, not the dead surface's:
    // a re-shown window's pane comes back labelled with what it last reported.
    let text = pane_text(&model.terminal, &model.pane_program, pane, id);
    stash_text(mux, pane, text);
    mux.surfaces.remove(&pane);
    model.shared.forget(id);
    if model.terminal.remove(id).is_some() {
        crate::delegate::forget_pane(model, id);
    }
}

/// The link dropped. A group that never reached its session goes; one that
/// did stays, greyed, for its tab menu to reconnect.
pub(crate) fn lost(model: &mut Model, group: TabGroupId, reason: &str, tx: &mut Tx) -> bool {
    let window = model.window_of_group(group).unwrap_or(0);
    let Some(index) = model.muxes.iter().position(|mux| mux.group == group) else {
        return false;
    };
    let mux = &model.muxes[index];
    let title = match &mux.session {
        Some(session) => format!("Lost {}", mux.target.label(session)),
        None => format!(
            "Could not open {}",
            mux.target.label(mux.target.program.name())
        ),
    };
    let reached = mux.session.is_some();
    let roams = matches!(mux.via, Via::Agent(_));
    let retries = mux.retries;
    if retries == 0 {
        // A remote that never opened has no group to reconnect to, but the
        // try can be made again with what it used.
        let retry = (!reached).then(|| crate::chrome::Retry {
            target: mux.target.clone(),
            args: mux.args.clone(),
            profile: Some(mux.profile.clone()),
            transport: mux.via.transport(),
        });
        if let Some(w) = model.window_mut(window) {
            w.notices.push(crate::chrome::Notice {
                title,
                detail: reason.to_owned(),
                source: None,
                group: reached.then_some(group),
                retry,
            });
        }
    }
    if !reached {
        end(model, index, tx);
        return true;
    }
    set_lost(model, group, true);
    if roams {
        model.muxes[index].retries += 1;
        relink(model, index, Duration::from_secs(1 << retries.min(5)));
    }
    true
}

/// A lost group attaches its session again, over a new link, into the tabs it has.
/// tmux redraws every pane on attach. A session gone in the meantime starts anew.
pub(crate) fn reconnect(model: &mut Model, at: crate::model::WindowId, index: usize) {
    let Some((mux, _)) = window_of(model, at, index) else {
        return;
    };
    if relink(model, mux, Duration::ZERO) {
        let group = model.muxes[mux].group;
        set_lost(model, group, false);
    }
}

/// The lost-session toast's reconnect. A group that ended or recovered on its
/// own only dismisses the toast.
pub(crate) fn reconnect_group(model: &mut Model, group: TabGroupId) {
    let window = model.window_of_group(group).unwrap_or(0);
    if let Some(w) = model.window_mut(window) {
        w.notices.retain(|notice| notice.group != Some(group));
    }
    if let Some(index) = model.muxes.iter().position(|mux| mux.group == group) {
        reconnect(model, window, index);
    }
}

/// The failed-open toast's try again: opens the remote with what it used.
pub(crate) fn retry(model: &mut Model, window: crate::model::WindowId, retry: &crate::chrome::Retry) {
    let via = Via::of(retry.transport);
    match attach_via(model, window, &retry.target, via, &retry.args, retry.profile.as_deref()) {
        Ok(group) => {
            if let Some(profile) = &retry.profile {
                if let Some(mux) = model.muxes.iter_mut().find(|mux| mux.group == group) {
                    mux.profile = profile.clone();
                }
            }
        }
        Err(err) => {
            let title = format!("Could not start {}", retry.target.program.name());
            note(
                model,
                window,
                crate::chrome::Notice {
                    title,
                    detail: err.to_string(),
                    source: None,
                    group: None,
                    retry: Some(retry.clone()),
                },
            );
        }
    }
}

/// A new link for the group's session, after `delay`. False when none could start.
fn relink(model: &mut Model, at: usize, delay: Duration) -> bool {
    let window = model.window_of_group(model.muxes[at].group).unwrap_or(0);
    let mux = &model.muxes[at];
    let Some(session) = mux.session.clone() else {
        return false;
    };
    let args = session_args(Session::Named(&session));
    let share = share_ssh(&model.config, Some(mux.profile.as_str()), &mux.target);
    let linked = link(
        &model.shared,
        &mux.target,
        &mux.via,
        &args,
        mux.group,
        &mux.panes,
        share,
        delay,
    );
    let input = match linked {
        Ok(input) => input,
        Err(err) => {
            let title = format!("Could not reconnect {}", mux.target.program.name());
            let group = mux.group;
            note(
                model,
                window,
                crate::chrome::Notice {
                    title,
                    detail: err.to_string(),
                    source: None,
                    group: Some(group),
                    retry: None,
                },
            );
            return false;
        }
    };
    let mux = &model.muxes[at];
    for (pane, id) in &mux.surfaces {
        model.shared.route_to_mux(*id, input.clone(), *pane);
        // A relinked pane answers nothing either: the new client is the
        // pane's terminal just as the old one was.
        if let Some(host) = model.terminal.get(*id) {
            host.surface.set_answers_off(true);
        }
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
    relabel_groups(model);
    let group = mux.group;
    crate::closing::forget(model, |close| close.group() == Some(group));
    let known: std::collections::HashSet<SurfaceId> = mux.surfaces.values().copied().collect();
    for id in mux.surfaces.values() {
        model.shared.forget(*id);
        model.terminal.remove(*id);
    }
    let window = model.window_ids().into_iter().next().unwrap_or(0);
    // A placeholder's surface is not in the mux's map.
    let placeholder: Vec<SurfaceId> = model
        .window(window)
        .into_iter()
        .flat_map(|window| &window.tabs)
        .filter(|tab| tab.group == Some(group))
        .flat_map(|tab| crate::tabs::surfaces_of(&tab.root))
        .filter(|id| !known.contains(id))
        .collect();
    for id in placeholder {
        model.shared.forget(id);
        model.terminal.remove(id);
    }
    let selected = model
        .active_tab(window)
        .map(|tab| crate::tabs::surfaces_of(&tab.root));
    let empty = model.window_mut(window).map(|window| {
        window.tabs.retain(|tab| tab.group != Some(group));
        window.tab_groups.retain(|entry| entry.id != group);
        if window.tabs.is_empty() {
            window.active = 0;
            return true;
        }
        window.active = selected
            .and_then(|surfaces| {
                window
                    .tabs
                    .iter()
                    .position(|tab| crate::tabs::surfaces_of(&tab.root) == surfaces)
            })
            .unwrap_or(window.active.min(window.tabs.len() - 1));
        false
    });
    if empty == Some(true) {
        tx.close_window();
        return;
    }
    crate::tabs::show_active(model, window);
    crate::tabs::focus_active(model, window, tx);
}

/// Closing a window's tab hides it. tmux keeps the window running. The
/// caller drops the tab and its surfaces.
pub(crate) fn hide(model: &mut Model, at: crate::model::WindowId, index: usize) {
    let Some((group, window)) = model
        .window(at)
        .and_then(|w| w.tabs.get(index))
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
    let mut torn_down: Vec<(u32, SurfaceId)> = Vec::new();
    for pane in panes {
        // The panes keep running with their modes set; a fresh surface here
        // or after a restart starts from the saved ones.
        if let Some(surface) = live.live.get(&pane) {
            mux.saved_modes.insert(pane, surface.input_modes());
        }
        live.live.remove(&pane);
        live.sizes.remove(&pane);
        if let Some(id) = mux.surfaces.remove(&pane) {
            torn_down.push((pane, id));
        }
    }
    drop(live);
    // The program text stays with the pane id as well: the re-shown window's
    // tab comes back labelled with what the program last reported.
    for (pane, id) in torn_down {
        let text = pane_text(&model.terminal, &model.pane_program, pane, id);
        stash_text(mux, pane, text);
    }
}

/// `group:window`, from the menu. The window's tab comes back selected and
/// its panes redraw from tmux.
pub(crate) fn show(model: &mut Model, id: &str) -> Option<crate::model::WindowId> {
    let Some((group, window)) = id
        .split_once(':')
        .and_then(|(group, window)| Some((group.parse().ok()?, window.parse().ok()?)))
    else {
        return None;
    };
    let group = TabGroupId(group);
    let Some(index) = model.muxes.iter().position(|mux| mux.group == group) else {
        return None;
    };
    let mux = &mut model.muxes[index];
    if !mux.hidden.remove(&window) {
        return None;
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
    let at_window = model.window_of_group(group)?;
    if let Some(at) = tab_of(model, at_window, group, window) {
        model.set_active(at_window, at);
        crate::tabs::show_active(model, at_window);
    }
    Some(at_window)
}

/// The selected tab's session, window, and focused pane.
fn focused(model: &Model, at: crate::model::WindowId) -> Option<(usize, u32, u32)> {
    let tab = model.active_tab(at)?;
    let window = tab.window?;
    let index = model
        .muxes
        .iter()
        .position(|mux| Some(mux.group) == tab.group)?;
    let surface = crate::tabs::surface_of(&tab)?;
    let pane = model.muxes[index]
        .surfaces
        .iter()
        .find(|(_, id)| **id == surface)
        .map(|(pane, _)| *pane)?;
    Some((index, window, pane))
}

/// A new tab on a session's tab is a new tmux window. tmux reports it back.
/// The session behind tab `index` and the tmux window it shows.
pub(crate) fn window_of(
    model: &Model,
    at: crate::model::WindowId,
    index: usize,
) -> Option<(usize, u32)> {
    let tab = model.tab(at, index)?;
    let mux = model
        .muxes
        .iter()
        .position(|mux| Some(mux.group) == tab.group)?;
    Some((mux, tab.window?))
}

/// Closing tab `index` kills its window: a session's tab whose link is up and
/// whose profile does not keep windows on close.
pub(crate) fn kills(model: &Model, at: crate::model::WindowId, index: usize) -> bool {
    let Some((mux, _)) = window_of(model, at, index) else {
        return false;
    };
    let mux = &model.muxes[mux];
    let lost = model.window(at).is_some_and(|w| {
        w.tab_groups
            .iter()
            .any(|entry| entry.id == mux.group && entry.lost)
    });
    let detach = model.config.on_close(&mux.profile) == crate::settings::OnClose::Detach;
    !lost && !detach
}

/// The selected tab's focused pane, closed in its session.
pub(crate) fn pane_close(model: &Model, at: crate::model::WindowId) -> Option<Close> {
    let (index, _, pane) = focused(model, at)?;
    let group = model.muxes[index].group;
    Some(Close::SessionPane { group, pane })
}

/// The mux and pane id a surface mirrors, when it is a session pane.
pub(crate) fn pane_of(model: &Model, surface: SurfaceId) -> Option<(usize, u32)> {
    model.muxes.iter().enumerate().find_map(|(index, mux)| {
        mux.surfaces
            .iter()
            .find(|(_, id)| **id == surface)
            .map(|(pane, _)| (index, *pane))
    })
}

/// Reset Pane on a session pane: a same-size refresh-client SIGWINCHes the
/// program into repainting, and a capture refills the mirror from the
/// session's own grid — the capture's redraw erases the mirror first.
pub(crate) fn reset_pane(model: &mut Model, index: usize, pane: u32) {
    let mux = &mut model.muxes[index];
    let mut commands = String::new();
    if let Some((cols, rows)) = mux.reported {
        commands.push_str(&tmux::refresh_client(cols, rows));
    }
    commands.push_str(&tmux::capture(pane));
    let _ = mux.input.send(commands.into_bytes());
}

/// Tab `index`'s window, closed in its session.
pub(crate) fn window_close(
    model: &Model,
    at: crate::model::WindowId,
    index: usize,
) -> Option<Close> {
    let (mux, window) = window_of(model, at, index)?;
    let group = model.muxes[mux].group;
    Some(Close::SessionWindow { group, window })
}

/// tmux kills the pane, and its window with the last one, or the window, as
/// iTerm2's close does. The tab goes when tmux reports the window gone.
pub(crate) fn kill(model: &Model, close: Close) {
    let (group, command) = match close {
        Close::SessionPane { group, pane } => {
            let there = model
                .muxes
                .iter()
                .find(|mux| mux.group == group)
                .is_some_and(|mux| mux.surfaces.contains_key(&pane));
            if !there {
                return;
            }
            (group, tmux::kill_pane(pane))
        }
        Close::SessionWindow { group, window } => {
            let there = model
                .muxes
                .iter()
                .find(|mux| mux.group == group)
                .is_some_and(|mux| mux.windows.iter().any(|one| one.id == window));
            if !there {
                return;
            }
            (group, tmux::kill_window(window))
        }
        Close::Pane(_) | Close::Tab(_) | Close::Hide { .. } => return,
    };
    if let Some(mux) = model.muxes.iter().find(|mux| mux.group == group) {
        let _ = mux.input.send(command.into_bytes());
    }
}

/// Asks the multiplexer, off the main thread, what other than a shell runs
/// where `close` would end it. An answer that does not come reads as nothing.
pub(crate) fn ask_running(model: &Model, at: crate::model::WindowId, close: Close) {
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
        // No link is left to ask: answer with nothing rather than leave the close waiting.
        model.shared.push_running(at, close, Vec::new());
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
        shared.push_running(at, close, running);
    });
}

const CURRENT: &str = "#{pane_current_command}";

/// The session keeps running in tmux. Every tab of it goes from here.
pub(crate) fn detach(
    model: &mut Model,
    at: crate::model::WindowId,
    index: usize,
    tx: &mut Tx,
) {
    if let Some((mux, _)) = window_of(model, at, index) {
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

pub(crate) fn open_window(model: &mut Model, at: crate::model::WindowId) -> bool {
    let Some((index, ..)) = focused(model, at) else {
        return false;
    };
    let _ = model.muxes[index]
        .input
        .send(tmux::new_window().into_bytes());
    model.muxes[index].new_window_pending = true;
    true
}

/// False when the selected tab is not a session's.
pub(crate) fn split(model: &Model, window: crate::model::WindowId, axis: Axis) -> bool {
    let Some((index, _, pane)) = focused(model, window) else {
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
pub(crate) fn resize(
    model: &mut Model,
    window: crate::model::WindowId,
    surface: SurfaceId,
    axis: Axis,
    cells: u16,
) -> bool {
    let Some((index, ..)) = focused(model, window) else {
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
pub(crate) fn report(model: &mut Model, at: crate::model::WindowId) {
    let Some((index, window, pane)) = focused(model, at) else {
        return;
    };
    let active = model.active(at);
    let shown = model.tab(at, active);
    let cell_px = shown
        .as_ref()
        .and_then(crate::tabs::surface_of)
        .and_then(|id| model.terminal.get(id))
        .map(|host| host.cell_px)
        .filter(|(w, h)| *w > 0 && *h > 0);
    let active_tab = model.active_tab(at);
    let size = match active_tab.as_ref().map(|tab| &tab.root) {
        Some(Node::Leaf(leaf)) => model
            .terminal
            .get(leaf.surface)
            .map(|host| (host.cols, host.rows))
            .filter(|(cols, rows)| *cols > 0 && *rows > 0),
        Some(Node::Split { .. }) => model.muxes[index].slot,
        None => None,
    };
    let mux = &mut model.muxes[index];
    if let Some(cell_px) = cell_px {
        mux.panes.lock().expect("panes").cell_px = cell_px;
    }
    // A same-size refresh-client still delivers SIGWINCH to the panes, so a
    // program that repaints on resize (vibe) redraws when its tab is opened,
    // not only when the size actually changed.
    let resend = size.is_some() && mux.selected != Some((window, pane));
    if let Some((cols, rows)) = size.filter(|size| mux.reported != Some(*size) || resend) {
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
        // Redraw the newly shown window from a capture, like a re-shown
        // hidden window does: output that arrived before its pane existed
        // may have been capped, and a restored session's pane can be blank
        // until tmux sends its screen again.
        let mut commands = tmux::select(window, pane);
        if let Some(shown) = mux.windows.iter().find(|one| one.id == window) {
            for pane in tmux::panes(&shown.layout) {
                commands.push_str(&tmux::capture(pane));
            }
        }
        let _ = mux.input.send(commands.into_bytes());
    }
}

/// A restored session's attach client starts at size zero, and tmux streams
/// no redraws to a zero-size client; the per-frame `report` only covers the
/// focused group, so a restored one stayed blank until its tab was opened.
/// Send each group its first tab's size once, here.
pub(crate) fn report_restored(model: &mut Model) {
    for index in 0..model.muxes.len() {
        if model.muxes[index].reported.is_some() {
            continue;
        }
        let group = model.muxes[index].group;
        let size = model
            .window(0)
            .into_iter()
            .flat_map(|w| &w.tabs)
            .find(|tab| tab.group == Some(group))
            .and_then(crate::tabs::surface_of)
            .and_then(|id| model.terminal.get(id))
            .map(|host| (host.cols, host.rows))
            .filter(|(cols, rows)| *cols > 0 && *rows > 0);
        if let Some((cols, rows)) = size {
            model.muxes[index].reported = Some((cols, rows));
            let mut commands = tmux::refresh_client(cols, rows);
            // tmux's attach redraw can arrive before the pane exists; capture
            // the active window's panes now that the group has a size.
            {
                let mux = &model.muxes[index];
                if let Some(window) = mux.windows.iter().find(|window| window.active) {
                    for pane in tmux::panes(&window.layout) {
                        commands.push_str(&tmux::capture(pane));
                    }
                }
            }
            let _ = model.muxes[index].input.send(commands.into_bytes());
        }
    }
}

/// One entry of a menu, shared by the pane's popup and the menu bar: the
/// same ids, labels, and greying out, so both act alike.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MenuTree {
    Item {
        id: String,
        label: String,
        enabled: bool,
    },
    /// A leaf with a short marker after its label: the popup draws it as a
    /// badge, the menu bar appends it to the label (it has no badge).
    Marked {
        id: String,
        label: String,
        mark: String,
        enabled: bool,
    },
    Separator,
    Submenu {
        label: String,
        enabled: bool,
        items: Vec<MenuTree>,
    },
}

impl MenuTree {
    fn popup(&self, menu: PopupMenu) -> PopupMenu {
        match self {
            MenuTree::Item { id, label, enabled } => {
                menu.item(PopupItem::new(id.clone(), label.clone()).enabled(*enabled))
            }
            MenuTree::Marked {
                id,
                label,
                mark,
                enabled,
            } => menu.item(
                PopupItem::new(id.clone(), label.clone())
                    .enabled(*enabled)
                    .badge(mark.clone()),
            ),
            MenuTree::Separator => menu.separator(),
            MenuTree::Submenu {
                label,
                enabled,
                items,
            } => {
                let inner = items
                    .iter()
                    .fold(PopupMenu::new(), |menu, item| item.popup(menu));
                match enabled {
                    true => menu.submenu(label.clone(), inner),
                    false => menu.submenu_enabled(label.clone(), inner, false),
                }
            }
        }
    }
}

/// The sections the Session menus hold: the hidden windows, then this
/// machine and each host it names with their programs, then vibe. `live` asks
/// a local program synchronously, as the popup may; the menu bar reads what
/// each target answered last, so it never waits.
pub(crate) fn menu_sections(model: &Model, live: bool) -> Vec<MenuTree> {
    let mut sections = Vec::new();
    if let Some(hidden) = hidden_section(model) {
        sections.push(hidden);
    }
    let mut hosts = vec![local_host(model, live)];
    let named = remote_hosts(model);
    for (host, targets) in &named {
        hosts.push(remote_host(model, host, targets, live, true));
    }
    let discovered: Vec<(String, Vec<Target>)> = crate::discovery::hosts()
        .into_iter()
        .filter(|host| !named.iter().any(|(name, _)| name == host))
        .map(|host| {
            let ssh = model
                .config
                .host(Some(&host))
                .map(|config| config.ssh.to_args())
                .unwrap_or_default();
            let targets = [Program::Tmux, Program::Rmux]
                .into_iter()
                .map(|program| Target {
                    program,
                    host: Some(host.clone()),
                    socket: None,
                    ssh: ssh.clone(),
                })
                .collect();
            (host, targets)
        })
        .collect();
    if !discovered.is_empty() {
        // Advertised, not configured: kept apart, and never called offline -
        // a service that goes away stops being listed at all.
        hosts.push(MenuTree::Submenu {
            label: "Discovered".to_owned(),
            enabled: true,
            items: discovered
                .iter()
                .map(|(host, targets)| remote_host(model, host, targets, live, false))
                .collect(),
        });
    }
    hosts.push(MenuTree::Separator);
    hosts.push(MenuTree::Item {
        id: "host-connect".to_owned(),
        label: "Connect to Host…".to_owned(),
        enabled: true,
    });
    sections.push(MenuTree::Submenu {
        label: "Hosts".to_owned(),
        enabled: true,
        items: hosts,
    });
    sections.push(new_tab_section(model));
    sections
}

/// A new tab in any profile, the default first and marked as such.
fn new_tab_section(model: &Model) -> MenuTree {
    let default = model.config.default_profile_name();
    let mut names: Vec<&str> = model.config.profile_names().collect();
    names.sort_by_key(|name| (*name != default, *name));
    MenuTree::Submenu {
        label: "New Tab".to_owned(),
        enabled: true,
        items: names
            .into_iter()
            .map(|name| MenuTree::Item {
                id: format!("session-new-tab:{name}"),
                label: match name == default {
                    true => format!("{name} (default)"),
                    false => name.to_owned(),
                },
                enabled: true,
            })
            .collect(),
    }
}

/// This machine's programs and vibe sessions, under one entry named for it.
fn local_host(model: &Model, live: bool) -> MenuTree {
    let mut items: Vec<MenuTree> = [Program::Tmux, Program::Rmux]
        .into_iter()
        .filter_map(|program| local_program(model, program, live))
        .collect();
    items.push(vibe_section(model));
    MenuTree::Submenu {
        label: machine_name(),
        enabled: true,
        items,
    }
}

/// This machine's name, short, for the menu's first entry.
fn machine_name() -> String {
    let Some(full) = rune_term_core::hyperlink::hostname() else {
        return "This machine".to_owned();
    };
    let short = full.split('.').next().unwrap_or_default();
    match short.is_empty() {
        true => "This machine".to_owned(),
        false => short.to_owned(),
    }
}

/// A local program's submenu. Its ids are the program's name, a dash, and the
/// action. A program that is not installed here still shows when a host names
/// it, as before, so Connect to Host stays reachable.
fn local_program(model: &Model, program: Program, live: bool) -> Option<MenuTree> {
    let name = program.name();
    let target = Target::local(program);
    let named = remote_targets(model)
        .iter()
        .any(|remote| remote.program == program);
    let sessions = match sessions_of(&target, live) {
        None if !named => return None,
        None => Vec::new(),
        Some(sessions) => sessions,
    };
    let attach: Vec<MenuTree> = sessions
        .iter()
        .filter(|session| !attached_here(model, &target, session))
        .map(|session| MenuTree::Item {
            id: format!("{name}-attach:{session}"),
            label: session.clone(),
            enabled: true,
        })
        .collect();
    let mut items = vec![
        MenuTree::Item {
            id: format!("{name}-new"),
            label: "New Session".to_owned(),
            enabled: true,
        },
        MenuTree::Item {
            id: format!("{name}-named"),
            label: "New Named Session…".to_owned(),
            enabled: true,
        },
    ];
    // Nothing to attach to: no submenu at all, as with the hidden-windows
    // section when there is nothing hidden.
    if !attach.is_empty() {
        items.push(MenuTree::Separator);
        items.push(MenuTree::Submenu {
            label: "Attach Session".to_owned(),
            enabled: true,
            items: attach,
        });
    }
    // Other servers here stay under their program; the ones on a host are
    // under that host.
    let servers: Vec<Target> = remote_targets(model)
        .into_iter()
        .filter(|remote| remote.program == program && remote.host.is_none())
        .collect();
    if !servers.is_empty() {
        items.push(MenuTree::Separator);
        items.extend(
            servers
                .iter()
                .map(|server| host_section(model, server, live)),
        );
    }
    Some(MenuTree::Submenu {
        label: name.to_owned(),
        enabled: true,
        items,
    })
}

/// Each host a profile, an open group or a connect names, with the targets
/// (program and server) on it, in host order.
fn remote_hosts(model: &Model) -> Vec<(String, Vec<Target>)> {
    let mut hosts: std::collections::BTreeMap<String, Vec<Target>> =
        std::collections::BTreeMap::new();
    for target in remote_targets(model) {
        if let Some(host) = &target.host {
            hosts.entry(host.clone()).or_default().push(target);
        }
    }
    // A configured host is in the menu even when no profile names it yet.
    for name in model.config.hosts.keys() {
        hosts.entry(name.clone()).or_default();
    }
    for (host, targets) in hosts.iter_mut() {
        let config = model.config.host(Some(host));
        // Both programs are offered, so one installed on the host shows even
        // when no profile names it yet; its listing reports a missing one.
        let ssh = targets
            .first()
            .map(|t| t.ssh.clone())
            .or_else(|| config.map(|c| c.ssh.to_args()))
            .unwrap_or_default();
        for program in [Program::Tmux, Program::Rmux] {
            let mux = config.and_then(|c| c.mux(program.name()));
            if mux.is_some_and(|mux| !mux.enabled) {
                continue;
            }
            if targets.iter().any(|t| t.program == program) {
                continue;
            }
            targets.push(Target {
                program,
                host: Some(host.clone()),
                socket: mux.and_then(|mux| mux.socket.clone()),
                ssh: ssh.clone(),
            });
        }
        // tmux first, then rmux; the default server before named ones.
        targets.sort_by(|a, b| {
            program_rank(a.program)
                .cmp(&program_rank(b.program))
                .then_with(|| a.socket.cmp(&b.socket))
        });
    }
    hosts.into_iter().collect()
}

fn program_rank(program: Program) -> u8 {
    match program {
        Program::Tmux => 0,
        Program::Rmux => 1,
    }
}

/// One host's entry: each program and server it runs, as its own section.
/// `mark` says whether an unreachable host may be called offline in the label.
fn remote_host(
    model: &Model,
    host: &str,
    targets: &[Target],
    live: bool,
    mark: bool,
) -> MenuTree {
    // The menu API has no badge, so an unreachable host says so in its label.
    let offline = mark
        && targets
            .iter()
            .all(|target| matches!(remote::cached(target), remote::Listed::Unreachable(_)));
    MenuTree::Submenu {
        label: match offline {
            true => format!("{host} (offline)"),
            false => host.to_owned(),
        },
        enabled: true,
        items: targets
            .iter()
            .map(|target| host_section(model, target, live))
            .collect(),
    }
}

/// The vibe submenu: a fresh session, then the logged ones grouped by
/// the folder they ran in, the current folder's group first.
fn vibe_section(model: &Model) -> MenuTree {
    let open = crate::vibe::open_here(model);
    let current = model
        .active_tab(0)
        .and_then(|tab| crate::tabs::cwd(model, &tab));
    let groups = crate::vibe::grouped(current.as_deref());
    let mut items = vec![
        MenuTree::Item {
            id: "vibe-new".to_owned(),
            label: "New Session".to_owned(),
            enabled: true,
        },
        MenuTree::Separator,
    ];
    for (cwd, sessions) in groups {
        let entries: Vec<MenuTree> = sessions
            .iter()
            .filter(|session| !open.contains(&session.id))
            .map(|session| MenuTree::Item {
                id: format!("vibe-resume:{}", session.id),
                label: crate::vibe::label(session),
                enabled: true,
            })
            .collect();
        if entries.is_empty() {
            continue;
        }
        items.push(MenuTree::Submenu {
            label: cwd.unwrap_or_else(|| "unknown folder".to_owned()),
            enabled: true,
            items: entries,
        });
    }
    MenuTree::Submenu {
        label: "vibe".to_owned(),
        enabled: true,
        items,
    }
}

/// The sections for the menu bar's Session menu, from the listings already in.
pub(crate) fn session_tree(model: &Model) -> Vec<MenuTree> {
    menu_sections(model, false)
}

/// The last time any window asked the targets for their sessions: the
/// refresh cadence is shared, so more windows do not mean more asking.
static REFRESHED: Mutex<Option<Instant>> = Mutex::new(None);

/// How long the listings go unasked for, across every window.
const REFRESH: Duration = Duration::from_secs(5);

/// Ask every target the menus name what it hosts, so the menu bar's answer
/// is fresh. A question per target is already out only while it runs, and
/// the asking itself is throttled across every window, so this is cheap to
/// call as often as the menus are rebuilt.
pub(crate) fn refresh_listings(model: &Model) {
    {
        let mut refreshed = REFRESHED.lock().expect("refreshed");
        if refreshed.is_some_and(|at| at.elapsed() < REFRESH) {
            return;
        }
        *refreshed = Some(Instant::now());
    }
    crate::vibe::invalidate();
    for program in [Program::Tmux, Program::Rmux] {
        remote::refresh(&Target::local(program));
    }
    for target in remote_targets(model) {
        remote::refresh(&target);
    }
}

/// Every hidden window, and the sessions to open.
pub(crate) fn menu(model: &Model, mut menu: PopupMenu) -> PopupMenu {
    for section in menu_sections(model, true) {
        menu = section.popup(menu.separator());
    }
    menu
}

/// Ends the shared ssh masters this app opened; the exit hook runs it.
pub(crate) fn close_shared_ssh() {
    target::close_shared_ssh();
}

/// Asks every host a profile names for its sessions, so the menu has them the first time it opens.
pub(crate) fn prefetch(model: &Model) {
    for target in remote_targets(model) {
        remote::refresh(&target);
    }
}

/// The hosts and servers a session profile or an open group names, for each program.
fn remote_targets(model: &Model) -> Vec<Target> {
    let mut targets: Vec<Target> = model
        .config
        .profiles
        .values()
        .filter_map(|profile| {
            profile_target(profile, model.config.host(profile.host.as_deref()))
        })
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

/// A host's entry for one program and server: a new session there, and the
/// sessions it last listed.
fn host_section(model: &Model, target: &Target, live: bool) -> MenuTree {
    // Under its host's entry, the program is what the section names.
    let place = match &target.socket {
        Some(server) => format!("{} ({server})", target.program.name()),
        None => target.program.name().to_owned(),
    };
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
    let listed = match live {
        true => remote::listing(target),
        false => remote::cached(target),
    };
    let sessions = match listed {
        remote::Listed::Missing => {
            return MenuTree::Submenu {
                label: place,
                enabled: true,
                items: vec![MenuTree::Item {
                    id: id("missing"),
                    label: "Not Installed".to_owned(),
                    enabled: false,
                }],
            };
        }
        remote::Listed::Asking => vec![MenuTree::Item {
            id: id("asking"),
            label: "Listing…".to_owned(),
            enabled: false,
        }],
        remote::Listed::Unreachable(said) => vec![
            MenuTree::Marked {
                id: id("unreachable"),
                label: said,
                mark: "offline".to_owned(),
                enabled: false,
            },
            MenuTree::Item {
                id: id("retry"),
                label: "Reconnect".to_owned(),
                enabled: true,
            },
        ],
        remote::Listed::Sessions(sessions) => sessions
            .iter()
            .filter(|session| !attached_here(model, target, session))
            .map(|session| MenuTree::Item {
                id: format!("{}:{session}", id("attach")),
                label: session.clone(),
                enabled: true,
            })
            .collect(),
    };
    let mut items = vec![
        MenuTree::Item {
            id: id("new"),
            label: "New Session".to_owned(),
            enabled: true,
        },
        MenuTree::Item {
            id: id("named"),
            label: "New Named Session…".to_owned(),
            enabled: true,
        },
    ];
    if !sessions.is_empty() {
        items.push(MenuTree::Separator);
        items.extend(sessions);
    }
    MenuTree::Submenu {
        label: place,
        enabled: true,
        items,
    }
}

/// The sessions a target offers. A local program is asked synchronously for
/// the popup; otherwise what it answered last stands, asking nothing.
fn sessions_of(target: &Target, live: bool) -> Option<Vec<String>> {
    match (&target.host, live) {
        (None, true) => sessions(target),
        _ => match remote::cached(target) {
            remote::Listed::Sessions(sessions) => Some(sessions),
            _ => None,
        },
    }
}

/// A menu id from [`program_menu`]. True when it was one.
pub(crate) fn menu_action(model: &mut Model, window: crate::model::WindowId, id: &str) -> bool {
    if id == "vibe-new" {
        crate::vibe::open(model, window, &[], None);
        return true;
    }
    if id == "host-connect" {
        let program = default_program(model);
        if let Some(w) = model.window_mut(window) {
            w.name_prompt = Some(NamePrompt::new(Naming::Host(program), ""));
        }
        return true;
    }
    if let Some(name) = id.strip_prefix("session-new-tab:") {
        crate::tabs::open_with_profile(model, window, name);
        return true;
    }
    if let Some(session) = id.strip_prefix("vibe-resume:") {
        open_vibe_session(model, window, session);
        return true;
    }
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
        Action::New => open_session(model, window, &target, Session::New),
        Action::Named => ask_name(model, window, target),
        Action::Attach(session) => open_session(model, window, &target, Session::Attach(session)),
        Action::Retry => {
            // A live ask: it clears the host's backoff and asks now.
            remote::listing(&target);
        }
    }
    true
}

enum Action<'a> {
    New,
    Named,
    Attach(&'a str),
    Retry,
}

/// Reopen a logged vibe session in a fresh tab: `vibe --resume <id>` in
/// the directory the session ran in, found again from the listing.
fn open_vibe_session(model: &mut Model, window: crate::model::WindowId, id: &str) {
    let Some(session) = crate::vibe::listing().into_iter().find(|s| s.id == id) else {
        return;
    };
    crate::vibe::open(
        model,
        window,
        &["--resume".to_owned(), id.to_owned()],
        session.cwd.as_deref(),
    );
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
        ("attach", Some(session)) => Action::Attach(session),
        ("retry", None) => Action::Retry,
        _ => return None,
    };
    let target = Target {
        program,
        host,
        socket,
        ssh: Vec::new(),
    };
    Some((target, action))
}

/// One Hidden Windows entry. Its windows, or with several sessions a submenu each. A
/// window goes by its tmux index, since windows running the same program share a name.
fn hidden_section(model: &Model) -> Option<MenuTree> {
    let mut sessions: Vec<(String, Vec<MenuTree>)> = Vec::new();
    for mux in &model.muxes {
        let windows: Vec<MenuTree> = mux
            .windows
            .iter()
            .filter(|window| mux.hidden.contains(&window.id))
            .map(|window| MenuTree::Item {
                id: format!("show-window:{}:{}", mux.group.0, window.id),
                label: format!("{}: {}", window.index, window.name),
                enabled: true,
            })
            .collect();
        if windows.is_empty() {
            continue;
        }
        let session = model
            .tab_group(0, mux.group)
            .map_or_else(|| "tmux".to_owned(), |group| group.label);
        sessions.push((session, windows));
    }
    let items = match sessions.len() {
        0 => return None,
        1 => sessions.pop().expect("one session").1,
        _ => sessions
            .into_iter()
            .map(|(session, windows)| MenuTree::Submenu {
                label: session.to_owned(),
                enabled: true,
                items: windows,
            })
            .collect(),
    };
    Some(MenuTree::Submenu {
        label: "Hidden Windows".to_owned(),
        enabled: true,
        items,
    })
}

fn attached_here(model: &Model, target: &Target, session: &str) -> bool {
    model
        .muxes
        .iter()
        .any(|mux| mux.target == *target && mux.session.as_deref() == Some(session))
}

/// Writes each attached group's label: `session@host`, and the program too
/// when another program on that host attached a session of the same name.
fn relabel_groups(model: &mut Model) {
    let muxes: Vec<(Target, String, TabGroupId)> = model
        .muxes
        .iter()
        .filter_map(|mux| Some((mux.target.clone(), mux.session.clone()?, mux.group)))
        .collect();
    for (target, session, group) in muxes {
        let base = target.label(&session);
        let shared = model.muxes.iter().any(|other| {
            other.target.host == target.host
                && other.target.program != target.program
                && other.session.as_deref() == Some(session.as_str())
        });
        let label = match shared {
            true => format!("{base} ({})", target.program.name()),
            false => base,
        };
        let windows = model.window_ids();
        for window in windows {
            if let Some(entry) = model
                .window_mut(window)
                .and_then(|w| w.tab_groups.iter_mut().find(|g| g.id == group))
            {
                entry.label = label.clone();
            }
        }
    }
}

/// A mux attached to nothing: what the group sends comes back on the receiver,
/// and its multiplexer speaks only through the updates the test pushes.
#[cfg(test)]
pub(crate) fn attach_by_hand(model: &mut Model) -> (TabGroupId, mpsc::Receiver<Vec<u8>>) {
    let group = TabGroupId(NEXT_GROUP.fetch_add(1, Ordering::Relaxed));
    let (input, rx) = mpsc::channel();
    model.window_mut(0).unwrap().tab_groups.push(TabGroup {
        id: group,
        label: "tmux".to_owned(),
        collapsed: false,
        lost: false,
    });
    model.muxes.push(Mux {
        group,
        target: Target::local(Program::Tmux),
        via: Via::Pipes,
        args: Vec::new(),
        retries: 0,
        session: None,
        saved_index: None,
        settling: false,
        saved_active: None,
        profile: model.config.default_profile_name().to_owned(),
        input,
        panes: Arc::new(Mutex::new(Panes::default())),
        windows: Vec::new(),
        restored: false,
        saved_modes: HashMap::new(),
        saved_text: HashMap::new(),
        surfaces: HashMap::new(),
        hidden: BTreeSet::new(),
        slot: None,
        reported: None,
        selected: None,
        resized: None,
        basis: HashMap::new(),
        sent: HashMap::new(),
        warned: BTreeSet::new(),
        new_window_pending: false,
    });
    (group, rx)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A model with its opening tab, as a window comes up with.
    fn model() -> Model {
        let mut model = crate::model::init();
        delegate::setup(&mut model, Arc::new(|| {}));
        model
    }

    /// A collapsed group comes back collapsed, since the strip's state is
    /// saved with the session, not rebuilt from tmux.
    #[cfg(feature = "pty")]
    #[test]
    fn a_collapsed_group_is_saved_with_its_session() {
        let mut model = model();
        let (group, _rx) = attach_by_hand(&mut model);
        if let Some(mux) = model.muxes.iter_mut().find(|mux| mux.group == group) {
            mux.session = Some("work".to_owned());
        }
        assert_eq!(snapshot(&model).first().map(|s| s.collapsed), Some(false));
        model
            .window_mut(0)
            .unwrap()
            .tab_groups
            .iter_mut()
            .find(|g| g.id == group)
            .unwrap()
            .collapsed = true;
        assert_eq!(snapshot(&model).first().map(|s| s.collapsed), Some(true));
    }

    /// The restore half: a group that comes back takes its saved fold.
    #[cfg(feature = "pty")]
    #[test]
    fn a_reattached_group_takes_back_its_folded_state() {
        let mut model = model();
        let (group, _rx) = attach_by_hand(&mut model);
        let folded = |model: &Model| {
            model
                .window(0)
                .unwrap()
                .tab_groups
                .iter()
                .find(|g| g.id == group)
                .unwrap()
                .collapsed
        };
        restore_collapsed(&mut model, group, false);
        assert!(!folded(&model), "an unfolded save leaves the strip alone");
        restore_collapsed(&mut model, group, true);
        assert!(folded(&model));
    }

    /// One window holding one pane of the given size.
    fn window(id: u32, pane: u32, active: bool) -> Window {
        window_sized(
            id,
            pane,
            active,
            Layout::Pane {
                id: pane,
                cols: 80,
                rows: 24,
            },
        )
    }

    fn window_sized(id: u32, pane: u32, active: bool, layout: Layout) -> Window {
        Window {
            id,
            index: id,
            name: format!("win{id}"),
            active,
            active_pane: pane,
            layout,
        }
    }

    /// An update from the multiplexer, processed as the poll delivers it.
    fn push(model: &mut Model, group: TabGroupId, update: Update) {
        model.shared.push_mux(group, update);
        delegate::poll(model, 0.0, &mut Tx::default());
    }

    fn surface_of(model: &Model) -> SurfaceId {
        let active = model.active(0);
        crate::tabs::surface_of(&model.window(0).unwrap().tabs[active]).unwrap()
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

    fn screen(model: &mut Model, surface: SurfaceId) -> String {
        let host = model.terminal.get_mut(surface).unwrap();
        host.render.update();
        (0..host.render.lines())
            .map(|line| host.render.text_row(line))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// What the group sent, as commands for the multiplexer's stdin.
    fn drain(rx: &mpsc::Receiver<Vec<u8>>) -> String {
        let mut out = String::new();
        while let Ok(bytes) = rx.try_recv() {
            out.push_str(&String::from_utf8_lossy(&bytes));
        }
        out
    }

    /// A scripted control-mode stream through the real read loop: the
    /// session's name and windows become tabs, output sent before its pane
    /// existed meets it there, and the commands the updates called for go
    /// back to the multiplexer.
    #[test]
    fn a_scripted_session_comes_out_as_tabs_with_its_output() {
        let mut model = model();
        let (group, rx) = attach_by_hand(&mut model);
        let panes = model.muxes[0].panes.clone();
        let input = model.muxes[0].input.clone();
        let stream = b"%session-changed $0 work\n\
                       %begin 1 1 1\n\
                       rune-window @0 0 1 %0 b25d,80x24,0,0,0 win0\n\
                       %end 1 1 1\n\
                       %output %0 hello\\015\\012\n";
        let ended = read(&stream[..], &panes, &model.shared, &input, group);
        assert_eq!(ended, Err(None), "the link ended without a word at EOF");
        delegate::poll(&mut model, 0.0, &mut Tx::default());
        assert_eq!(model.muxes[0].session.as_deref(), Some("work"));
        assert_eq!(
            model.window(0).unwrap().tabs.len(),
            2,
            "the local tab and the session's"
        );
        let active = model.active(0);
        assert_eq!(model.window(0).unwrap().tabs[active].group, Some(group));
        let active = model.active(0);
        assert_eq!(model.window(0).unwrap().tabs[active].window, Some(0));
        let pane = surface_of(&model);
        assert!(
            screen(&mut model, pane).contains("hello"),
            "{}",
            screen(&mut model, pane)
        );
        let commands = drain(&rx);
        assert!(commands.contains("list-windows"), "{commands}");
        assert!(commands.contains("capture-pane"), "{commands}");
    }

    /// A session tab closed in a second window hides that window's tmux
    /// window, not the one at the same index in the primary.
    #[test]
    fn hiding_a_second_window_s_tab_hides_its_own_mux_window() {
        let mut model = model();
        let (group, _rx) = attach_by_hand(&mut model);
        push(
            &mut model,
            group,
            Update::Windows(vec![window(0, 0, true), window(1, 1, false)]),
        );
        let second = model
            .window(0)
            .unwrap()
            .tabs
            .iter()
            .find(|tab| tab.group == Some(group) && tab.window == Some(1))
            .cloned()
            .expect("the session's second window");
        let other = model.open_window(second, 38.0);
        let kept = model.window(0).unwrap().tabs.len();
        crate::closing::request(
            &mut model,
            other,
            Close::Hide {
                group,
                window: 1,
            },
            &mut Tx::default(),
        );
        let mux = &model.muxes[0];
        assert!(mux.hidden.contains(&1));
        assert!(!mux.hidden.contains(&0));
        assert!(mux.surfaces.contains_key(&0));
        assert!(!mux.surfaces.contains_key(&1));
        {
            let panes = mux.panes.lock().expect("panes");
            assert!(panes.live.contains_key(&0));
            assert!(!panes.live.contains_key(&1));
        }
        assert_eq!(model.window(0).unwrap().tabs.len(), kept);
        assert!(model.window(other).unwrap().tabs.is_empty());
    }

    /// A close for a pane the session no longer has sends nothing: tmux may
    /// have reused the id.
    #[test]
    fn a_close_for_a_gone_pane_sends_nothing() {
        let mut model = model();
        let (group, rx) = attach_by_hand(&mut model);
        kill(
            &model,
            Close::SessionPane {
                group,
                pane: 7,
            },
        );
        assert!(drain(&rx).is_empty());
        push(&mut model, group, Update::Windows(vec![window(0, 0, true)]));
        kill(
            &model,
            Close::SessionPane {
                group,
                pane: 0,
            },
        );
        assert!(drain(&rx).contains("kill-pane -t %0"));
    }

    /// A dialog for a session window that disappears goes with it.
    #[test]
    fn a_gone_session_window_takes_its_confirm_with_it() {
        let mut model = model();
        let (group, _rx) = attach_by_hand(&mut model);
        push(&mut model, group, Update::Windows(vec![window(0, 0, true)]));
        model.window_mut(0).unwrap().closing = Some(crate::closing::PendingClose::Confirm {
            window: 0,
            close: Close::SessionWindow {
                group,
                window: 0,
            },
            running: vec!["vim".to_owned()],
        });
        push(&mut model, group, Update::Windows(Vec::new()));
        assert_eq!(model.window(0).unwrap().closing, None);
    }

    /// A mux pane answers nothing: the multiplexer is the pane's terminal
    /// and already answered, so a second reply would come back as input.
    #[test]
    fn a_mux_pane_leaves_queries_to_the_multiplexer() {
        let mut model = model();
        let (group, rx) = attach_by_hand(&mut model);
        push(&mut model, group, Update::Windows(vec![window(0, 0, true)]));
        let pane = surface_of(&model);
        let _ = drain(&rx);
        model
            .terminal
            .get(pane)
            .unwrap()
            .surface
            .inject_output(b"\x1b]11;?\x07\x1b[c");
        let sent = drain(&rx);
        assert!(!sent.contains("1b 5d 31 31"), "the color reply went out: {sent}");
        assert!(!sent.contains("1b 5b 3f 36 32"), "the DA1 reply went out: {sent}");
        // Typed input still reaches the multiplexer.
        model
            .terminal
            .get(pane)
            .unwrap()
            .surface
            .write("x".as_bytes().to_vec());
        assert!(drain(&rx).contains("78"), "typed input still goes through");
    }

    /// Reset Pane on a session pane goes through the multiplexer: a
    /// same-size refresh-client repaints the program, and a capture refills
    /// the mirror, whose own redraw erases it first.
    #[test]
    fn reset_pane_on_a_session_pane_repaints_and_recaptures() {
        let mut model = model();
        let (group, rx) = attach_by_hand(&mut model);
        push(&mut model, group, Update::Windows(vec![window(0, 0, true)]));
        let at = model
            .window(0)
            .unwrap()
            .tabs
            .iter()
            .position(|tab| tab.group == Some(group))
            .unwrap();
        model.set_active(0, at);
        let _ = drain(&rx);
        model.muxes[0].reported = Some((80, 24));
        let surface = surface_of(&model);
        assert!(crate::reset::pane(&mut model, surface));
        let sent = drain(&rx);
        assert!(sent.contains("refresh-client -C 80x24"), "{sent}");
        assert!(sent.contains("capture-pane -p -e -N -t %0"), "{sent}");
    }

    /// A restored session is not the active tab, so the per-frame report
    /// never reaches it; it still gets a `refresh-client -C` with its first
    /// tab's size once, or tmux streams it no redraws until it is opened.
    #[test]
    fn a_restored_session_gets_its_size_while_in_the_background() {
        let mut model = model();
        let (group, rx) = attach_by_hand(&mut model);
        model.muxes[0].restored = true;
        push(&mut model, group, Update::Windows(vec![window(0, 0, true)]));
        let active = model.active(0);
        assert_ne!(model.window(0).unwrap().tabs[active].group, Some(group));
        let sent = drain(&rx);
        assert!(sent.contains("refresh-client -C 80x24"), "{sent}");
        assert!(sent.contains("capture-pane"), "the panes are redrawn: {sent}");
        assert_eq!(model.muxes[0].reported, Some((80, 24)));
        // Once reported, it is the focused report's job again.
        report_restored(&mut model);
        assert!(drain(&rx).is_empty());
        // Opening the session's tab resends the size even when unchanged: a
        // same-size refresh-client still SIGWINCHes the panes, so a program
        // that repaints on resize redraws when its tab is shown.
        let at = model
            .window(0)
            .unwrap()
            .tabs
            .iter()
            .position(|tab| tab.group == Some(group))
            .unwrap();
        model.set_active(0, at);
        model.muxes[0].selected = None;
        let _ = drain(&rx);
        report(&mut model, 0);
        let sent = drain(&rx);
        assert!(sent.contains("refresh-client -C 80x24"), "{sent}");
        assert!(
            sent.contains("capture-pane"),
            "the shown window redraws from a capture: {sent}"
        );
    }

    /// A server option the attach depends on is reported once per link when
    /// it is wrong, and not at all when it is right.
    #[test]
    fn a_wrong_server_option_is_reported_once() {
        let mut model = model();
        let (group, _rx) = attach_by_hand(&mut model);
        push(&mut model, group, Update::Windows(vec![window(0, 0, true)]));
        let option = |name: &str, value: &str| Update::Option {
            name: name.to_owned(),
            value: Some(value.to_owned()),
        };
        push(&mut model, group, option("focus-events", "off"));
        push(&mut model, group, option("focus-events", "off"));
        push(&mut model, group, option("allow-passthrough", "on"));
        let notes: Vec<_> = model
            .window(0)
            .unwrap()
            .notices
            .iter()
            .filter(|notice| notice.group.is_none())
            .collect();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(
            notes[0].detail.contains("focus-events"),
            "{}",
            notes[0].detail
        );
    }

    /// A capture reply redraws the pane it names, as a shown hidden window
    /// is filled.
    #[test]
    fn a_capture_reply_redraws_its_pane() {
        let mut model = model();
        let (group, _rx) = attach_by_hand(&mut model);
        push(&mut model, group, Update::Windows(vec![window(0, 0, true)]));
        let panes = model.muxes[0].panes.clone();
        let input = model.muxes[0].input.clone();
        let stream = b"%begin 2 2 1\n\
                       rune-capture %0 2 2\n\
                       %end 2 2 1\n\
                       %begin 3 3 1\n\
                       from the capture\n\
                       %end 3 3 1\n";
        let ended = read(&stream[..], &panes, &model.shared, &input, group);
        assert_eq!(ended, Err(None));
        let pane = surface_of(&model);
        assert!(
            screen(&mut model, pane).contains("from the capture"),
            "{}",
            screen(&mut model, pane)
        );
    }

    #[test]
    fn a_scripted_exit_names_its_reason() {
        let mut model = model();
        let (group, _rx) = attach_by_hand(&mut model);
        let panes = model.muxes[0].panes.clone();
        let input = model.muxes[0].input.clone();
        let ended = read(
            &b"%exit server exited\n"[..],
            &panes,
            &model.shared,
            &input,
            group,
        );
        assert_eq!(ended, Ok(Some("server exited".to_owned())));
    }

    #[test]
    fn a_silent_link_end_has_no_reason() {
        let mut model = model();
        let (group, _rx) = attach_by_hand(&mut model);
        let panes = model.muxes[0].panes.clone();
        let input = model.muxes[0].input.clone();
        let ended = read(&b""[..], &panes, &model.shared, &input, group);
        assert_eq!(ended, Err(None));
    }

    /// The windows become tabs, and the tab strip follows the window tmux
    /// has current.
    #[test]
    fn a_listing_becomes_tabs_and_follows_tmuxs_active_window() {
        let mut model = model();
        let (group, _rx) = attach_by_hand(&mut model);
        push(
            &mut model,
            group,
            Update::Windows(vec![window(0, 0, false), window(1, 1, true)]),
        );
        assert_eq!(model.window(0).unwrap().tabs.len(), 3);
        let active = model.active(0);
        assert_eq!(model.window(0).unwrap().tabs[active].group, Some(group));
        let active = model.active(0);
        assert_eq!(model.window(0).unwrap().tabs[active].window, Some(1));
        push(
            &mut model,
            group,
            Update::Windows(vec![window(0, 0, true), window(1, 1, false)]),
        );
        let active = model.active(0);
        assert_eq!(model.window(0).unwrap().tabs[active].window, Some(0));
    }

    /// A new window in a listing takes focus when its group is showing, and
    /// leaves an unrelated tab alone otherwise.
    #[test]
    fn a_new_window_in_a_listing_takes_focus_only_when_its_group_shows() {
        let mut model = model();
        let (group, _rx) = attach_by_hand(&mut model);
        push(&mut model, group, Update::Windows(vec![window(0, 0, true)]));
        let active = model.active(0);
        assert_eq!(model.window(0).unwrap().tabs[active].window, Some(0));
        push(
            &mut model,
            group,
            Update::Windows(vec![window(0, 0, false), window(1, 1, true)]),
        );
        let active = model.active(0);
        assert_eq!(model.window(0).unwrap().tabs[active].window, Some(1));

        crate::tabs::open(&mut model, 0);
        let active = model.active(0);
        let local = crate::tabs::surface_of(&model.window(0).unwrap().tabs[active]);
        push(
            &mut model,
            group,
            Update::Windows(vec![
                window(0, 0, false),
                window(1, 1, false),
                window(2, 2, true),
            ]),
        );
        assert_eq!(model.window(0).unwrap().tabs.len(), 5);
        assert_eq!(
            crate::tabs::tab_of_surface(&model, local.unwrap()),
            Some(model.active(0)),
            "the new window left the local tab"
        );
    }

    /// cmd+T sends new-window; even if the listing that adds the window still
    /// marks the old one active (the notification lags), the new tab is the
    /// one focused.
    #[test]
    fn a_window_we_asked_for_takes_focus_even_when_not_marked_active() {
        let mut model = model();
        let (group, _rx) = attach_by_hand(&mut model);
        push(&mut model, group, Update::Windows(vec![window(0, 0, true)]));
        let active = model.active(0);
        assert_eq!(model.window(0).unwrap().tabs[active].window, Some(0));
        assert!(open_window(&mut model, 0));
        assert!(model.muxes[0].new_window_pending);
        // The new window is in the listing but the old one still shows active.
        push(
            &mut model,
            group,
            Update::Windows(vec![window(0, 0, true), window(1, 1, false)]),
        );
        let active = model.active(0);
        assert_eq!(model.window(0).unwrap().tabs[active].window, Some(1));
        assert!(!model.muxes[0].new_window_pending, "the listing answered");
    }

    /// rmux answers new-window with %session-window-changed before
    /// %window-add, so the client pushes a degraded listing (its cache still
    /// lacks the new window) before the real one; focus must still land.
    #[test]
    fn a_new_window_after_a_degraded_listing_still_takes_focus() {
        let mut model = model();
        let (group, rx) = attach_by_hand(&mut model);
        push(&mut model, group, Update::Windows(vec![window(0, 0, true)]));
        let _ = drain(&rx);
        assert!(open_window(&mut model, 0));
        let _ = drain(&rx);
        // The notification's own listing: the cache knows only the old window.
        push(&mut model, group, Update::Windows(vec![window(0, 0, false)]));
        // The listing the window-add asked for.
        push(
            &mut model,
            group,
            Update::Windows(vec![window(0, 0, false), window(1, 1, true)]),
        );
        let active = model.active(0);
        assert_eq!(
            model.window(0).unwrap().tabs[active].window,
            Some(1),
            "the new tab did not take focus"
        );
    }

    /// A listing after a loss clears the greyed flag and the retry count
    /// together: one link state, not two that can drift.
    #[test]
    fn a_listing_after_a_loss_clears_the_grey_and_the_retries() {
        let mut model = model();
        let (group, _rx) = attach_by_hand(&mut model);
        push(&mut model, group, Update::Session("work".to_owned()));
        push(&mut model, group, Update::Windows(vec![window(0, 0, true)]));
        model
            .shared
            .push_mux_lost(group, "connection lost".to_owned());
        delegate::poll(&mut model, 0.0, &mut Tx::default());
        assert!(model
            .window(0)
            .unwrap()
            .tab_groups
            .iter()
            .any(|entry| entry.id == group && entry.lost));
        model.muxes[0].retries = 1;
        push(&mut model, group, Update::Windows(vec![window(0, 0, true)]));
        assert!(!model
            .window(0)
            .unwrap()
            .tab_groups
            .iter()
            .any(|entry| entry.id == group && entry.lost));
        assert_eq!(model.muxes[0].retries, 0);
    }

    /// A session reattached at startup must not take focus on its first
    /// listing: the handover picked the tab to show.
    #[test]
    fn a_restored_session_keeps_the_handover_selection_on_its_first_listing() {
        let mut model = model();
        let (group, _rx) = attach_by_hand(&mut model);
        model.muxes[0].restored = true;
        crate::tabs::open(&mut model, 0);
        let local = model.active(0);
        push(&mut model, group, Update::Windows(vec![window(0, 0, true)]));
        assert_eq!(model.window(0).unwrap().tabs.len(), 3);
        assert_eq!(model.active(0), local, "the restored session took focus");
    }

    /// The multiplexer going away takes its tabs; the rest stays.
    #[test]
    fn a_session_going_away_closes_its_tabs_and_keeps_the_local_one() {
        let mut model = model();
        let (group, _rx) = attach_by_hand(&mut model);
        push(&mut model, group, Update::Windows(vec![window(0, 0, true)]));
        push(
            &mut model,
            group,
            Update::Exit(Some("server exited".to_owned())),
        );
        assert_eq!(model.window(0).unwrap().tabs.len(), 1);
        assert!(model.muxes.is_empty());
        assert!(model
            .window(0)
            .unwrap()
            .tab_groups
            .iter()
            .all(|entry| entry.id != group));
        assert!(!model.window(0).unwrap().notices.is_empty(), "the reason was named");
    }

    /// A link lost after the session was reached greys its group and keeps
    /// its tabs for a reconnect; one that never got there goes.
    #[test]
    fn a_lost_link_greys_a_session_group_and_ends_a_failed_one() {
        let mut model = model();
        let (group, _rx) = attach_by_hand(&mut model);
        push(&mut model, group, Update::Session("work".to_owned()));
        push(&mut model, group, Update::Windows(vec![window(0, 0, true)]));
        model
            .shared
            .push_mux_lost(group, "connection lost".to_owned());
        delegate::poll(&mut model, 0.0, &mut Tx::default());
        assert!(
            model
                .window(0)
                .unwrap()
                .tab_groups
                .iter()
                .any(|entry| entry.id == group && entry.lost),
            "the group did not grey out"
        );
        assert_eq!(model.window(0).unwrap().tabs.len(), 2, "its tabs stay");

        let (gone, _) = attach_by_hand(&mut model);
        model.shared.push_mux_lost(gone, "no such host".to_owned());
        delegate::poll(&mut model, 0.0, &mut Tx::default());
        assert!(model
            .window(0)
            .unwrap()
            .tab_groups
            .iter()
            .all(|entry| entry.id != gone));
        assert!(!model.muxes.iter().any(|mux| mux.group == gone));
        let failed = model
            .window(0)
            .unwrap()
            .notices
            .last()
            .expect("the failed open notice");
        assert_eq!(failed.group, None, "nothing to reconnect to");
        assert!(failed.retry.is_some(), "but the try can be made again");
    }

    /// Keys reach a pane in the form its own modes ask for: legacy bytes by
    /// default, application SS3 once the pane turned that mode on, and back
    /// when it turns it off. Kitty CSI u is the exception: the multiplexer
    /// in the middle may not pass it through, so ctrl chords keep their
    /// legacy C0 bytes even in kitty mode.
    #[test]
    fn pane_keys_follow_the_modes_the_pane_sets() {
        let mut model = model();
        let (group, rx) = attach_by_hand(&mut model);
        push(&mut model, group, Update::Windows(vec![window(0, 0, true)]));
        let pane = surface_of(&model);
        send_key(
            &mut model,
            pane,
            term_vt::Key::Char('c'),
            term_vt::Modifiers::CTRL,
        );
        assert!(drain(&rx).ends_with(" 03\n"), "legacy ctrl+c is 0x03");

        deliver(&model.muxes[0].panes, &model.shared, 0, b"\x1b[>1u");
        send_key(
            &mut model,
            pane,
            term_vt::Key::Char('c'),
            term_vt::Modifiers::CTRL,
        );
        assert!(
            drain(&rx).ends_with(" 03\n"),
            "ctrl+c stays 0x03 through a mux even in kitty mode"
        );
        send_key(
            &mut model,
            pane,
            term_vt::Key::Enter,
            term_vt::Modifiers::CTRL | term_vt::Modifiers::SHIFT,
        );
        assert!(
            drain(&rx).ends_with(" 0a\n"),
            "ctrl+shift+enter stays legacy LF through a mux in kitty mode"
        );
        send_key(
            &mut model,
            pane,
            term_vt::Key::Enter,
            term_vt::Modifiers::SHIFT,
        );
        assert!(
            drain(&rx).ends_with(" 1b 5b 31 33 3b 32 75\n"),
            "shift+enter still uses kitty CSI 13;2u through a mux"
        );

        deliver(&model.muxes[0].panes, &model.shared, 0, b"\x1b[<u");
        send_key(
            &mut model,
            pane,
            term_vt::Key::Char('c'),
            term_vt::Modifiers::CTRL,
        );
        assert!(drain(&rx).ends_with(" 03\n"), "popped back to legacy");

        deliver(&model.muxes[0].panes, &model.shared, 0, b"\x1b[?1h");
        send_key(
            &mut model,
            pane,
            term_vt::Key::Right,
            term_vt::Modifiers::empty(),
        );
        assert!(
            drain(&rx).ends_with(" 1b 4f 43\n"),
            "application cursor keys are SS3"
        );

        deliver(&model.muxes[0].panes, &model.shared, 0, b"\x1b[?1l");
        send_key(
            &mut model,
            pane,
            term_vt::Key::Right,
            term_vt::Modifiers::empty(),
        );
        assert!(drain(&rx).ends_with(" 1b 5b 43\n"), "back to CSI");
    }

    /// A reattach replays the pane's saved modes into its fresh surface: the
    /// escapes that set them are not part of what tmux replays.
    /// A pane's title and OSC 7501 records are keyed by the multiplexer's pane
    /// id, so they survive the pane's surface being recreated — a re-shown
    /// window's tab comes back labelled with what the program last reported.
    #[test]
    fn a_recreated_pane_keeps_its_title_and_status() {
        let mut model = model();
        let (group, _rx) = attach_by_hand(&mut model);
        push(&mut model, group, Update::Windows(vec![window(0, 0, true)]));
        let pane = surface_of(&model);
        deliver(
            &model.muxes[0].panes,
            &model.shared,
            0,
            b"\x1b]2;rerun\x07\x1b]7501;state=working:app=maki:title=cmVydW4=:msg=YnVzeQ==\x07",
        );
        delegate::poll(&mut model, 0.0, &mut Tx::default());
        let at = model
            .window(0)
            .unwrap()
            .tabs
            .iter()
            .position(|tab| tab.group == Some(group))
            .expect("the session's tab");
        assert_eq!(model.window(0).unwrap().tabs[at].title, "rerun");
        assert!(
            model.window(0).unwrap().tabs[at].status.is_some(),
            "the report reached the tab"
        );

        // The pane's surface is recreated, as a re-shown window does.
        let mark = model.terminal.get(pane).unwrap().mark;
        release(&mut model, 0, 0, pane);
        let recreated = open_pane(&mut model, 0, 0, mark, 80, 24);
        assert_ne!(recreated, pane, "the surface is a new one");
        // As sync_tabs does when it rebuilds the tab around the new surface.
        let window = model.window_mut(0).unwrap();
        let tab = &mut window.tabs[at];
        if let crate::chrome::Node::Leaf(leaf) = &mut tab.root {
            leaf.surface = recreated;
        }
        crate::tabs::follow_pane(&mut model, recreated);
        crate::tabs::refresh_status(&mut model, recreated);

        let tab = &model.window(0).unwrap().tabs[at];
        assert_eq!(tab.title, "rerun", "the title survived the recreation");
        let status = tab.status.as_ref().expect("the status survived");
        assert_eq!(status.title, "rerun");
        assert_eq!(status.subtitle, "working · busy");
    }

    /// Hiding a window tears its panes' surfaces down too; their program text
    /// is stashed by pane id, and the re-shown window's rebuilt tab is labelled
    /// from it again.
    #[test]
    fn a_hidden_window_comes_back_with_its_tabs_text() {
        let mut model = model();
        let (group, _rx) = attach_by_hand(&mut model);
        push(&mut model, group, Update::Windows(vec![window(0, 0, true)]));
        let pane = surface_of(&model);
        deliver(
            &model.muxes[0].panes,
            &model.shared,
            0,
            b"\x1b]2;rerun\x07\x1b]7501;state=working:app=maki:title=cmVydW4=:msg=YnVzeQ==\x07",
        );
        delegate::poll(&mut model, 0.0, &mut Tx::default());
        let at = model
            .window(0)
            .unwrap()
            .tabs
            .iter()
            .position(|tab| tab.group == Some(group))
            .expect("the session's tab");
        assert_eq!(model.window(0).unwrap().tabs[at].title, "rerun");
        assert!(model.window(0).unwrap().tabs[at].status.is_some());

        crate::tabs::close(&mut model, 0, at, &mut Tx::default());
        let stashed = model.muxes[0]
            .saved_text
            .get(&0)
            .expect("the hidden pane's text was stashed by pane id");
        assert_eq!(stashed.title, "rerun");
        assert!(stashed.status.is_some());
        assert!(!model.muxes[0].surfaces.contains_key(&0));

        assert!(show(&mut model, &format!("{}:0", group.0)).is_some());
        let tab = &model.window(0).unwrap().tabs[at];
        assert_ne!(
            crate::tabs::surface_of(tab).unwrap(),
            pane,
            "the re-shown pane has a fresh surface"
        );
        assert_eq!(tab.title, "rerun", "the rebuilt tab got its title back");
        let status = tab
            .status
            .as_ref()
            .expect("the rebuilt tab got its status back");
        assert_eq!(status.title, "rerun");
        assert_eq!(status.subtitle, "working · busy");
    }

    #[test]
    fn a_reattached_pane_gets_its_saved_modes() {
        let mut first = model();
        let (group, _rx) = attach_by_hand(&mut first);
        push(&mut first, group, Update::Windows(vec![window(0, 0, true)]));
        let pane = surface_of(&first);
        deliver(
            &first.muxes[0].panes,
            &first.shared,
            0,
            b"\x1b[?1h\x1b[>1u\x1b[?1002h\x1b[?1006h\x1b[?2004h\x1b[?1004h",
        );
        let saved = first.terminal.get(pane).unwrap().surface.input_modes();

        let mut again = model();
        let (group, rx) = attach_by_hand(&mut again);
        again.muxes[0].restored = true;
        again.muxes[0].saved_modes.insert(0, saved);
        push(&mut again, group, Update::Windows(vec![window(0, 0, true)]));
        let at = again
            .window(0)
            .unwrap()
            .tabs
            .iter()
            .position(|tab| tab.group == Some(group))
            .expect("the session's tab");
        let pane = crate::tabs::surface_of(&again.window(0).unwrap().tabs[at]).unwrap();
        assert_eq!(
            again.terminal.get(pane).unwrap().surface.input_modes(),
            saved,
            "the saved modes were not replayed"
        );
        send_key(
            &mut again,
            pane,
            term_vt::Key::Char('c'),
            term_vt::Modifiers::CTRL,
        );
        assert!(
            drain(&rx).ends_with(" 03\n"),
            "ctrl chords stay legacy through a mux even with kitty replayed"
        );
    }

    /// A hidden window's panes keep running with their modes set; the pane
    /// that comes back when the window is shown starts from them, here and
    /// after a restart.
    #[test]
    fn a_reshown_pane_gets_the_modes_it_kept_hidden() {
        let mut model = model();
        let (group, _rx) = attach_by_hand(&mut model);
        push(
            &mut model,
            group,
            Update::Windows(vec![window(0, 0, true), window(1, 1, false)]),
        );
        let at = model
            .window(0)
            .unwrap()
            .tabs
            .iter()
            .position(|tab| tab.group == Some(group))
            .expect("the session's tab");
        let pane = crate::tabs::surface_of(&model.window(0).unwrap().tabs[at]).unwrap();
        deliver(
            &model.muxes[0].panes,
            &model.shared,
            0,
            b"\x1b[?1h\x1b[?2004h\x1b[?1002h\x1b[?1006h",
        );
        let saved = model.terminal.get(pane).unwrap().surface.input_modes();

        crate::tabs::close(&mut model, 0, at, &mut Tx::default());
        assert_eq!(model.muxes[0].saved_modes.get(&0), Some(&saved));

        assert!(show(&mut model, &format!("{}:0", group.0)).is_some());
        let at = model
            .window(0)
            .unwrap()
            .tabs
            .iter()
            .position(|tab| tab.group == Some(group) && tab.window == Some(0))
            .expect("the window's tab is back");
        let pane = crate::tabs::surface_of(&model.window(0).unwrap().tabs[at]).unwrap();
        assert_eq!(
            model.terminal.get(pane).unwrap().surface.input_modes(),
            saved,
            "the shown pane lost the modes it kept hidden"
        );
    }

    /// A split layout is a tab of two leaves, sized as the layout says.
    #[test]
    fn a_split_layout_is_two_leaves_sized_as_tmux_says() {
        let mut model = model();
        let (group, _rx) = attach_by_hand(&mut model);
        let layout = Layout::Split {
            axis: term_mux::Axis::Vertical,
            cols: 80,
            rows: 24,
            children: vec![
                Layout::Pane {
                    id: 0,
                    cols: 80,
                    rows: 12,
                },
                Layout::Pane {
                    id: 1,
                    cols: 80,
                    rows: 12,
                },
            ],
        };
        push(
            &mut model,
            group,
            Update::Windows(vec![window_sized(0, 0, true, layout)]),
        );
        let active = model.active(0);
        let tab = &model.window(0).unwrap().tabs[active];
        assert_eq!(crate::tabs::surfaces_of(&tab.root).len(), 2);
        let Node::Split { left, right, .. } = &tab.root else {
            panic!("a split");
        };
        for side in [left, right] {
            let Node::Leaf(leaf) = &**side else {
                panic!("a leaf");
            };
            assert_eq!((leaf.cols, leaf.rows), (80, 12));
            let host = model.terminal.get(leaf.surface).unwrap();
            assert_eq!((host.cols, host.rows), (80, 12));
        }
    }

    /// A closed tab's window is hidden: its panes go, tmux keeps it, and the
    /// hidden menu brings it back through a capture.
    #[test]
    fn a_hidden_window_comes_back_from_its_capture() {
        let mut model = model();
        let (group, rx) = attach_by_hand(&mut model);
        push(
            &mut model,
            group,
            Update::Windows(vec![window(0, 0, true), window(1, 1, false)]),
        );
        let index = model.active(0);
        crate::tabs::close(&mut model, 0, index, &mut Tx::default());
        assert_eq!(model.muxes[0].hidden, BTreeSet::from([0]));
        assert_eq!(
            model.window(0).unwrap().tabs.len(),
            2,
            "the hidden window's tab is gone, the other stays"
        );
        assert!(
            !model.muxes[0].surfaces.contains_key(&0),
            "the hidden window's panes are gone"
        );

        assert!(show(&mut model, &format!("{}:0", group.0)).is_some());
        assert_eq!(model.window(0).unwrap().tabs.len(), 3);
        let active = model.active(0);
        assert_eq!(model.window(0).unwrap().tabs[active].window, Some(0));
        assert!(
            drain(&rx).contains("capture-pane"),
            "the shown window redraws from a capture"
        );
        assert!(show(&mut model, &format!("{}:0", group.0)).is_none(), "shown once");
    }

    /// Detaching drops the tabs and tells the multiplexer; its session keeps
    /// running there.
    #[test]
    fn detaching_drops_the_tabs_and_tells_the_multiplexer() {
        let mut model = model();
        let (group, rx) = attach_by_hand(&mut model);
        push(&mut model, group, Update::Windows(vec![window(0, 0, true)]));
        let at = model.active(0);
        detach(&mut model, 0, at, &mut Tx::default());
        assert_eq!(model.window(0).unwrap().tabs.len(), 1);
        assert!(model.muxes.is_empty());
        assert!(model
            .window(0)
            .unwrap()
            .tab_groups
            .iter()
            .all(|entry| entry.id != group));
        assert!(drain(&rx).contains("detach-client"), "the client detached");
    }

    /// The menu bar's tree offers what the listings answered, under the
    /// pane menu's ids, and skips what is already open here. The target is a
    /// server of its own, since a refresh from another test would overwrite
    /// the default server's answer.
    #[test]
    fn the_menu_bars_tree_offers_what_the_listings_answered() {
        let mut model = crate::model::init();
        let target = Target {
            program: Program::Tmux,
            host: None,
            socket: Some(format!("rune-term-{}-menu", std::process::id())),
            ssh: Vec::new(),
        };
        model.hosts.push(target.clone());
        remote::seed(&target, remote::Listed::Sessions(vec!["work".to_owned(), "play".to_owned()]));
        let mut ids = Vec::new();
        collect_ids(&session_tree(&model), &mut ids);
        let socket = target.socket.as_deref().unwrap();
        let id = |action: &str| format!("tmux-{action}/{socket}");
        let attach = |session: &str| format!("tmux-attach/{socket}:{session}");
        for id in [
            id("new"),
            id("named"),
            attach("work"),
            attach("play"),
            "host-connect".to_owned(),
        ] {
            assert!(ids.contains(&id), "{id} missing from {ids:?}");
        }

        // A session open here is not offered again.
        let (group, _rx) = attach_by_hand(&mut model);
        model.muxes[0].target = target.clone();
        model.muxes[0].session = Some("work".to_owned());
        {
            let entry = model
                .window_mut(0)
                .unwrap()
                .tab_groups
                .iter_mut()
                .find(|entry| entry.id == group)
                .expect("the group");
            entry.label = target.label("work");
        }
        let mut ids = Vec::new();
        collect_ids(&session_tree(&model), &mut ids);
        assert!(
            !ids.contains(&attach("work")),
            "the open session was offered again: {ids:?}"
        );
        assert!(ids.contains(&attach("play")));
    }

    /// A program with no sessions to attach to shows no Attach Session
    /// submenu at all, and a server with none keeps no dangling separator.
    #[test]
    fn a_program_with_no_sessions_offers_nothing_to_attach() {
        let mut model = crate::model::init();
        remote::seed(
            &Target::local(Program::Rmux),
            remote::Listed::Sessions(Vec::new()),
        );
        let server = Target {
            program: Program::Tmux,
            host: None,
            socket: Some(format!("rune-term-{}-empty", std::process::id())),
            ssh: Vec::new(),
        };
        model.hosts.push(server.clone());
        remote::seed(&server, remote::Listed::Sessions(Vec::new()));
        let tree = session_tree(&model);

        let machine = submenu(&tree, &machine_name()).expect("the machine entry");
        let MenuTree::Submenu { items, .. } = machine else {
            panic!("a submenu");
        };
        let program = submenu(items, "rmux").expect("the rmux entry");
        let MenuTree::Submenu { items, .. } = program else {
            panic!("a submenu");
        };
        assert_eq!(
            items.len(),
            2,
            "an empty Attach Session submenu was offered: {items:?}"
        );

        let socket = server.socket.as_deref().unwrap();
        let section = submenu(&tree, &format!("tmux ({socket})")).expect("the server entry");
        let MenuTree::Submenu { items, .. } = section else {
            panic!("a submenu");
        };
        assert_eq!(items.len(), 2, "a dangling separator: {items:?}");
        assert!(items.iter().all(|item| !matches!(item, MenuTree::Separator)));
    }

    /// One remote host is one entry, however many programs it runs.
    #[test]
    fn a_host_with_two_programs_is_listed_once() {
        let mut model = crate::model::init();
        let host = "rune-term-test.invalid";
        let target = |program| Target {
            program,
            host: Some(host.to_owned()),
            socket: None,
            ssh: Vec::new(),
        };
        model
            .hosts
            .extend([target(Program::Tmux), target(Program::Rmux)]);
        let tree = session_tree(&model);
        let MenuTree::Submenu { items, .. } = submenu(&tree, host).expect("the host entry") else {
            panic!("a submenu");
        };
        let programs: Vec<&str> = items
            .iter()
            .filter_map(|item| match item {
                MenuTree::Submenu { label, .. } => Some(label.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(programs, ["tmux", "rmux"]);
        let mut ids = Vec::new();
        collect_ids(&tree, &mut ids);
        assert!(ids.contains(&format!("tmux-new@{host}")));
        assert!(ids.contains(&format!("rmux-new@{host}")));
    }

    /// Two programs on one host with the same session name tell themselves
    /// apart, and the survivor goes back to the plain label.
    #[test]
    fn a_shared_session_name_carries_the_program() {
        let mut model = model();
        let (a, _) = attach_by_hand(&mut model);
        let (b, _) = attach_by_hand(&mut model);
        for (group, program) in [(a, Program::Tmux), (b, Program::Rmux)] {
            let mux = model
                .muxes
                .iter_mut()
                .find(|mux| mux.group == group)
                .expect("the mux");
            mux.target = Target {
                program,
                host: Some("box".to_owned()),
                socket: None,
                ssh: Vec::new(),
            };
            mux.session = Some("work".to_owned());
        }
        relabel_groups(&mut model);
        let label = |model: &Model, group| {
            model
                .window(0)
                .and_then(|w| w.tab_groups.iter().find(|g| g.id == group))
                .map(|g| g.label.clone())
                .unwrap_or_default()
        };
        assert_eq!(label(&model, a), "work@box (tmux)");
        assert_eq!(label(&model, b), "work@box (rmux)");
        assert!(attached_here(
            &model,
            &model.muxes[0].target.clone(),
            "work"
        ));
        model.muxes.retain(|mux| mux.group != b);
        relabel_groups(&mut model);
        assert_eq!(label(&model, a), "work@box", "alone again");
    }

    /// A restored group's placeholder becomes its first real tab.
    #[test]
    fn a_listing_takes_over_the_placeholder() {
        let mut model = model();
        let (group, _rx) = attach_by_hand(&mut model);
        placeholder(&mut model, group, "work@box");
        let before = model.window(0).expect("a window").tabs.len();
        let standin = crate::tabs::surface_of(&model.window(0).expect("a window").tabs[before - 1])
            .expect("a placeholder surface");
        push(&mut model, group, Update::Windows(vec![window(0, 0, true)]));
        let tabs = &model.window(0).expect("a window").tabs;
        assert_eq!(tabs.len(), before, "the placeholder was reused, not kept");
        assert!(
            tabs.iter()
                .any(|tab| tab.group == Some(group) && tab.window == Some(0)),
            "the placeholder became the real tab"
        );
        assert!(model.terminal.get(standin).is_none(), "its surface went");
    }

    /// Restored blocks end in their saved order whatever order the listings
    /// arrive in, and the saved keys are dropped once every block settled.
    #[test]
    fn restored_blocks_keep_their_order_whatever_arrives_first() {
        let mut model = model();
        let (a, _) = attach_by_hand(&mut model);
        let (b, _) = attach_by_hand(&mut model);
        let surface = crate::tabs::surface_of(&model.window(0).expect("a window").tabs[0])
            .expect("a surface");
        model
            .window_mut(0)
            .expect("a window")
            .restore
            .push((surface, 2));
        for (group, index) in [(a, 0), (b, 1)] {
            let mux = model
                .muxes
                .iter_mut()
                .find(|mux| mux.group == group)
                .expect("the mux");
            mux.saved_index = Some(index);
            mux.settling = true;
        }
        // B's listing arrives first, A's second.
        push(&mut model, b, Update::Windows(vec![window(0, 0, true)]));
        push(&mut model, a, Update::Windows(vec![window(0, 0, true)]));
        let groups: Vec<Option<TabGroupId>> = model
            .window(0)
            .expect("a window")
            .tabs
            .iter()
            .map(|tab| tab.group)
            .collect();
        assert_eq!(groups, [Some(a), Some(b), None], "the saved strip order");
        assert!(
            model.muxes.iter().all(|mux| mux.saved_index.is_none()),
            "the keys are dropped once settled"
        );
    }

    /// A restored group comes back on the tmux window that was active.
    #[test]
    fn a_restored_group_takes_its_saved_active_window() {
        let mut model = model();
        let (group, _rx) = attach_by_hand(&mut model);
        let index = model
            .muxes
            .iter()
            .position(|mux| mux.group == group)
            .expect("the mux");
        model.muxes[index].saved_active = Some(2);
        // Apply without a poll: the poll would consume the reveal request
        // the restore sets, before the test can see it.
        apply(
            &mut model,
            group,
            Update::Windows(vec![window(0, 0, false), window(1, 1, false), window(2, 2, true)]),
            &mut Tx::default(),
        );
        let tab = &model.window(0).expect("a window").tabs[model.active(0)];
        assert_eq!(tab.window, Some(2), "the active window is shown");
        assert!(model.muxes[index].saved_active.is_none(), "taken once");
        assert!(
            model.window(0).expect("a window").reveal_active,
            "the strip reveals the restored tab"
        );
    }

    /// The quit-time refresh must note the active surface before the session
    /// snapshot reads it: the snapshot names each group's saved active window
    /// from that surface, so noting it after would save the previous quit's
    /// focus (or none, at the first quit).
    #[cfg(feature = "pty")]
    #[test]
    fn a_quit_refresh_saves_the_focused_window_not_the_previous_one() {
        let mut model = model();
        let (group, _rx) = attach_by_hand(&mut model);
        push(&mut model, group, Update::Session("work".to_owned()));
        push(
            &mut model,
            group,
            Update::Windows(vec![window(0, 0, false), window(1, 1, true)]),
        );
        // The listing left the second window's tab active, and nothing has
        // noted the active surface yet, as at a first quit.
        assert_eq!(model.shared.active_surface(), None);
        crate::delegate::refresh_handover_notes(&mut model, 0);
        let sessions = model.shared.sessions();
        assert_eq!(sessions.len(), 1, "the group was snapshotted");
        assert_eq!(
            sessions[0].active,
            Some(1),
            "the snapshot names the window focused at this quit"
        );
    }


    /// A host nothing answers on says so where the menu can show it.
    #[test]
    fn an_unreachable_host_is_marked_offline() {
        let mut model = crate::model::init();
        let host = "rune-term-test.invalid";
        for program in [Program::Tmux, Program::Rmux] {
            let target = Target {
                program,
                host: Some(host.to_owned()),
                socket: None,
                ssh: Vec::new(),
            };
            model.hosts.push(target.clone());
            remote::seed(
                &target,
                remote::Listed::Unreachable("ssh: connect: no route".to_owned()),
            );
        }
        let tree = session_tree(&model);
        let Some(MenuTree::Submenu { label, items, .. }) = submenu(&tree, &format!("{host} (offline)"))
        else {
            panic!("the host is not marked offline: {tree:?}");
        };
        assert!(label.ends_with("(offline)"));
        let mut ids = Vec::new();
        collect_ids(items, &mut ids);
        assert!(ids.iter().any(|id| id.ends_with("@rune-term-test.invalid")), "{ids:?}");
        let marks: Vec<(String, String)> = marked(&tree)
            .into_iter()
            .filter(|(id, _)| id.ends_with(&format!("unreachable@{host}")))
            .collect();
        assert_eq!(marks.len(), 2, "both programs are marked: {marks:?}");
        assert!(marks.iter().all(|(_, mark)| mark == "offline"), "{marks:?}");
    }

    /// A host announced on the local network is listed apart, and an ssh
    /// that cannot reach it does not call it offline: the advertisement is
    /// the sign it is up.
    #[cfg(feature = "mdns")]
    #[test]
    fn a_host_found_on_the_network_is_listed_apart_and_never_offline() {
        crate::discovery::seed("mdns-test._ssh._tcp.local.", "rune-term-mdns.invalid");
        let model = crate::model::init();
        for program in [Program::Tmux, Program::Rmux] {
            remote::seed(
                &Target {
                    program,
                    host: Some("rune-term-mdns.invalid".to_owned()),
                    socket: None,
                    ssh: Vec::new(),
                },
                remote::Listed::Unreachable("no route".to_owned()),
            );
        }
        let tree = session_tree(&model);
        let Some(MenuTree::Submenu { items, .. }) = submenu(&tree, "Discovered") else {
            panic!("a Discovered submenu");
        };
        assert!(
            items.iter().any(|item| matches!(
                item,
                MenuTree::Submenu { label, .. } if label == "rune-term-mdns.invalid"
            )),
            "the found host is listed: {items:?}"
        );
        assert!(
            submenu(&tree, "rune-term-mdns.invalid (offline)").is_none(),
            "it is advertised, so not called offline"
        );
    }

    /// Sharing ssh: the profile's word, then the host's, then yes.
    #[test]
    fn sharing_ssh_prefers_the_profiles_word() {
        let mut config = crate::settings::ConfigFile::default();
        let target = Target {
            program: Program::Tmux,
            host: Some("box".to_owned()),
            socket: None,
            ssh: Vec::new(),
        };
        assert!(share_ssh(&config, None, &target), "shared by default");
        config.hosts.insert(
            "box".to_owned(),
            crate::settings::HostConfig {
                master: false,
                ..crate::settings::HostConfig::default()
            },
        );
        assert!(!share_ssh(&config, None, &target), "the host says no");
        config
            .profiles
            .get_mut("Default")
            .expect("the default profile")
            .master = Some(true);
        assert!(share_ssh(&config, Some("Default"), &target), "the profile wins");
        assert!(!share_ssh(&config, Some("missing"), &target));
    }

    /// A configured host is in the menu without a profile, with what it enables.
    #[test]
    fn a_configured_host_lists_what_it_enables() {
        let mut model = crate::model::init();
        let host = "rune-term-test.invalid";
        model.config.hosts.insert(
            host.to_owned(),
            crate::settings::HostConfig {
                tmux: crate::settings::HostMux {
                    enabled: false,
                    ..crate::settings::HostMux::default()
                },
                rmux: crate::settings::HostMux {
                    socket: Some("work".to_owned()),
                    ..crate::settings::HostMux::default()
                },
                ..crate::settings::HostConfig::default()
            },
        );
        let tree = session_tree(&model);
        let Some(MenuTree::Submenu { items, .. }) = submenu(&tree, host) else {
            panic!("the host entry");
        };
        let programs: Vec<&str> = items
            .iter()
            .filter_map(|item| match item {
                MenuTree::Submenu { label, .. } => Some(label.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(programs, ["rmux (work)"]);
        let mut ids = Vec::new();
        collect_ids(&tree, &mut ids);
        assert!(ids.contains(&format!("rmux-new/work@{host}")), "{ids:?}");
    }

    /// A profile with no ssh words of its own takes the host's.
    #[test]
    fn a_profile_takes_the_hosts_ssh_words() {
        let mut config = crate::settings::ConfigFile::default();
        config.hosts.insert(
            "box".to_owned(),
            crate::settings::HostConfig {
                ssh: crate::settings::SshOptions {
                    args: vec!["-A".to_owned()],
                    ..crate::settings::SshOptions::default()
                },
                ..crate::settings::HostConfig::default()
            },
        );
        let mut profile = crate::settings::Profile {
            backend: "tmux".to_owned(),
            host: Some("box".to_owned()),
            ..crate::settings::Profile::default()
        };
        config.hosts.get_mut("box").unwrap().tmux.socket = Some("work".to_owned());
        let (target, _) = profile_target(&profile, config.host(Some("box"))).unwrap();
        assert_eq!(target.ssh, ["-A"]);
        assert_eq!(target.socket.as_deref(), Some("work"), "and its socket name");
        profile.ssh.args = vec!["-p".to_owned(), "2222".to_owned()];
        let (target, _) = profile_target(&profile, config.host(Some("box"))).unwrap();
        assert_eq!(target.ssh, ["-p", "2222"], "its own words win");
    }

    /// A host named for one program still offers the other, so one installed
    /// there shows even when no profile names it.
    #[test]
    fn a_host_named_for_one_program_offers_both() {
        let mut model = crate::model::init();
        let host = "rune-term-test.invalid";
        model.hosts.push(Target {
            program: Program::Tmux,
            host: Some(host.to_owned()),
            socket: None,
            ssh: Vec::new(),
        });
        let tree = session_tree(&model);
        let Some(MenuTree::Submenu { items, .. }) = submenu(&tree, host) else {
            panic!("the host entry");
        };
        let programs: Vec<&str> = items
            .iter()
            .filter_map(|item| match item {
                MenuTree::Submenu { label, .. } => Some(label.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(programs, ["tmux", "rmux"]);
        let mut ids = Vec::new();
        collect_ids(&tree, &mut ids);
        assert!(ids.contains(&format!("rmux-new@{host}")));
    }

    /// Every marked leaf in the tree: its id and marker.
    fn marked(tree: &[MenuTree]) -> Vec<(String, String)> {
        let mut found = Vec::new();
        for entry in tree {
            match entry {
                MenuTree::Marked { id, mark, .. } => found.push((id.clone(), mark.clone())),
                MenuTree::Submenu { items, .. } => found.extend(marked(items)),
                _ => {}
            }
        }
        found
    }

    /// The submenu labelled `label`, wherever it is.
    fn submenu<'a>(tree: &'a [MenuTree], label: &str) -> Option<&'a MenuTree> {
        for entry in tree {
            let MenuTree::Submenu { label: found, items, .. } = entry else {
                continue;
            };
            if found.as_str() == label {
                return Some(entry);
            }
            if let Some(found) = submenu(items, label) {
                return Some(found);
            }
        }
        None
    }

    /// The Session menu keeps the hosts together and offers a new tab in
    /// every profile.
    #[test]
    fn the_session_menu_groups_hosts_and_offers_every_profile() {
        let mut model = model();
        let tree = session_tree(&model);
        assert!(submenu(&tree, "Hosts").is_some(), "a Hosts submenu");
        let Some(MenuTree::Submenu { items, .. }) = submenu(&tree, "New Tab") else {
            panic!("a New Tab submenu");
        };
        assert!(items.iter().any(|item| {
            matches!(item, MenuTree::Item { id, .. } if id.starts_with("session-new-tab:Default"))
        }));
        let before = model.window(0).unwrap().tabs.len();
        assert!(menu_action(&mut model, 0, "session-new-tab:Default"));
        assert_eq!(model.window(0).unwrap().tabs.len(), before + 1);
    }

    /// A menu item acts on the window it was picked in, not the primary one.
    #[test]
    fn a_menu_new_tab_opens_in_its_own_window() {
        let mut model = model();
        let other = model.open_window(model.tab(0, 0).expect("the tab"), 38.0);
        let before = model.window(other).unwrap().tabs.len();
        assert!(menu_action(&mut model, other, "session-new-tab:Default"));
        assert_eq!(model.window(other).unwrap().tabs.len(), before + 1);
        assert_eq!(
            model.window(0).unwrap().tabs.len(),
            1,
            "the tab opened in the primary window"
        );
    }

    /// A group attached in a second window keeps its placeholder there.
    #[test]
    fn a_placeholder_lands_in_the_window_holding_its_group() {
        let mut model = model();
        let other = model.open_window(model.tab(0, 0).expect("the tab"), 38.0);
        let group = TabGroupId(NEXT_GROUP.fetch_add(1, Ordering::Relaxed));
        model.window_mut(other).unwrap().tab_groups.push(TabGroup {
            id: group,
            label: "work@box".to_owned(),
            collapsed: false,
            lost: false,
        });
        placeholder(&mut model, group, "work@box");
        assert_eq!(model.window(other).unwrap().tabs.len(), 2);
        assert_eq!(
            model.window(0).unwrap().tabs.len(),
            1,
            "the placeholder landed in the primary window"
        );
    }

    fn collect_ids(tree: &[MenuTree], ids: &mut Vec<String>) {
        for entry in tree {
            match entry {
                MenuTree::Item { id, .. } | MenuTree::Marked { id, .. } => ids.push(id.clone()),
                MenuTree::Submenu { items, .. } => collect_ids(items, ids),
                MenuTree::Separator => {}
            }
        }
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
    fn a_local_profile_names_no_session() {
        assert!(profile_target(&crate::settings::Profile::default(), None).is_none());
        let remote = crate::settings::Profile {
            backend: "rmux".to_owned(),
            host: Some(" box ".to_owned()),
            session: Some(String::new()),
            ..Default::default()
        };
        let (target, session) = profile_target(&remote, None).unwrap();
        assert_eq!(target.program, Program::Rmux);
        assert_eq!(target.host.as_deref(), Some("box"));
        assert_eq!(session, None, "a blank session starts a new one each time");
    }

    #[test]
    fn a_host_connected_to_stays_in_the_menu_with_its_own_sessions() {
        let mut model = crate::model::init();
        assert!(menu_action(&mut model, 0, "host-connect"));
        model.window_mut(0).unwrap().name_prompt.as_mut().unwrap().edit.text = "a host".to_owned();
        submit_name(&mut model, 0);
        assert!(model.window(0).unwrap().name_prompt.as_ref().unwrap().error.is_some());
        model.window_mut(0).unwrap().name_prompt.as_mut().unwrap().edit.text = "rune-term-test.invalid".to_owned();
        submit_name(&mut model, 0);
        assert!(model.window(0).unwrap().name_prompt.is_none());
        let menu = menu(&model, PopupMenu::new());
        assert!(menu.find("rmux-new@rune-term-test.invalid").is_some());
        assert!(menu.find("rmux-named@rune-term-test.invalid").is_some());
    }

    #[test]
    fn a_blank_name_closes_the_prompt_and_starts_nothing() {
        let mut model = crate::model::init();
        ask_name(&mut model, 0, Target::local(Program::Tmux));
        model.window_mut(0).unwrap().name_prompt.as_mut().unwrap().edit.text = "  ".to_owned();
        submit_name(&mut model, 0);
        assert!(model.window(0).unwrap().name_prompt.is_none());
        assert!(model.muxes.is_empty());
    }
}
