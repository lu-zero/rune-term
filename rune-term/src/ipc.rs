//! Local control IPC server (read-only scaffolding).
//!
//! A background thread accepts NDJSON connections on an owner-scoped Unix
//! socket and serves protocol requests. Requests that require live UI state
//! are bridged to the main thread via the shared control queue.

use std::io::{BufReader, BufWriter};
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[cfg(unix)]
use std::os::unix::net::UnixListener;

use term_control::codec::{read_message, write_message};
use term_control::{
    AppInfo, PaneInfo, ProfileInfo, Request, Response, TabInfo, WindowInfo, PROTOCOL_VERSION,
};

use crate::delegate::{HostEvent, Shared};
use crate::model::Model;
use crate::settings::ConfigFile;

/// One control socket this instance bound.
struct Bound {
    path: PathBuf,
    /// Device and inode at bind time, so a file another instance rebound is
    /// never removed or woken by this one.
    id: (u64, u64),
    thread: Option<JoinHandle<()>>,
}

pub struct Server {
    /// The sockets this instance bound: its own pid-named one, and the
    /// well-known one when no live instance held it.
    bound: Vec<Bound>,
    stop: Arc<AtomicBool>,
    #[cfg(unix)]
    quit_stop: Arc<AtomicBool>,
    #[cfg(unix)]
    quit_thread: Option<JoinHandle<()>>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        #[cfg(unix)]
        {
            self.quit_stop.store(true, Ordering::Relaxed);
            if let Some(thread) = self.quit_thread.take() {
                let _ = thread.join();
            }
        }
        // Wake each accept loop this instance still owns; one whose file was
        // rebound by another instance is left to the exiting process.
        for bound in &self.bound {
            if file_id(&bound.path) == Some(bound.id) {
                #[cfg(unix)]
                let _ = std::os::unix::net::UnixStream::connect(&bound.path);
            }
        }
        for bound in &mut self.bound {
            if file_id(&bound.path) == Some(bound.id) {
                if let Some(handle) = bound.thread.take() {
                    let _ = handle.join();
                }
                term_control::transport::cleanup_socket(&bound.path);
            }
        }
    }
}

#[cfg(unix)]
fn file_id(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn file_id(_path: &std::path::Path) -> Option<(u64, u64)> {
    None
}

fn idle() -> Server {
    Server {
        bound: Vec::new(),
        stop: Arc::new(AtomicBool::new(true)),
        #[cfg(unix)]
        quit_stop: Arc::new(AtomicBool::new(true)),
        #[cfg(unix)]
        quit_thread: None,
    }
}

pub fn start(shared: Arc<Shared>) -> Server {
    if cfg!(test) || std::env::var_os("RUNE_TERM_DISABLE_IPC").is_some() {
        return idle();
    }
    let Some(dir) = term_control::socket_dir() else {
        return idle();
    };
    let mut server = idle();
    server.stop = Arc::new(AtomicBool::new(false));
    // This instance's own socket, named by pid: no other live instance holds
    // that name, so instances cannot steal each other's socket.
    let own = term_control::instance_socket_path(std::process::id())
        .unwrap_or_else(|| dir.join(format!("control-{}.sock", std::process::id())));
    listen(own, Arc::clone(&shared), &mut server);
    // The well-known socket only when no live instance holds it; otherwise this
    // instance still answers on its own pid-named socket.
    let primary = dir.join(term_control::SOCKET_NAME);
    #[cfg(unix)]
    let primary_free = !live_instance(&primary);
    #[cfg(not(unix))]
    let primary_free = true;
    if primary_free {
        listen(primary, Arc::clone(&shared), &mut server);
    } else {
        eprintln!(
            "rune-term: another instance owns the default control socket; this one answers on its own pid-named socket only"
        );
    }
    #[cfg(unix)]
    {
        use std::time::{SystemTime, UNIX_EPOCH};
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let token = format!("{}-{nanos}", std::process::id());
        for bound in &server.bound {
            let _ = term_control::publish_token_for(&bound.path, &token);
        }
        server.watch_quit_requests(shared, token);
    }
    server
}

/// Whether a live instance answers on `path`: a stale socket file from an
/// earlier fast exit refuses the connection and reads as not live.
#[cfg(unix)]
fn live_instance(path: &Path) -> bool {
    matches!(
        term_control::transport::round_trip(path, &term_control::Request::Info),
        Ok(term_control::Response::Info { .. })
    )
}

/// The sockets this instance bound, for the fast-exit hook.
#[cfg(unix)]
static MY_BOUND: std::sync::Mutex<Vec<(PathBuf, (u64, u64))>> = std::sync::Mutex::new(Vec::new());

/// Remove this instance's control sockets at a fast exit, where `Server::drop`
/// never runs. Only files still bound by this instance are removed.
pub(crate) fn cleanup_own_sockets() {
    #[cfg(unix)]
    {
        let bound = std::mem::take(&mut *MY_BOUND.lock().unwrap_or_else(|e| e.into_inner()));
        for (path, id) in bound {
            if file_id(&path) == Some(id) {
                term_control::transport::cleanup_socket(&path);
            }
        }
    }
}

#[cfg(unix)]
impl Server {
    /// A quit request can arrive when the control socket is unavailable, and
    /// a resting window may not run another frame. Watch it off the UI thread.
    fn watch_quit_requests(&mut self, shared: Arc<Shared>, token: String) {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        self.quit_stop = stop;
        self.quit_thread = thread::Builder::new()
            .name("rune-term-quit-marker".to_owned())
            .spawn(move || {
                while !stop_thread.load(Ordering::Relaxed) {
                    if term_control::take_quit_request(&token) {
                        shared.push(crate::delegate::HostEvent::Quit);
                        return;
                    }
                    thread::sleep(Duration::from_millis(200));
                }
            })
            .ok();
    }
}

#[cfg(not(unix))]
fn listen(_path: PathBuf, _shared: Arc<Shared>, _server: &mut Server) {}

#[cfg(unix)]
fn listen(path: PathBuf, shared: Arc<Shared>, server: &mut Server) {
    let listener = match term_control::transport::bind(&path) {
        Ok(l) => l,
        Err(err) => {
            eprintln!(
                "rune-term: failed to bind control socket {}: {err}",
                path.display()
            );
            return;
        }
    };
    let Some(id) = file_id(&path) else {
        return;
    };
    let stop = Arc::clone(&server.stop);
    let path_thread = path.clone();
    let thread = thread::Builder::new()
        .name("rune-term-ipc".to_owned())
        .spawn(move || serve(listener, path_thread, stop, shared))
        .ok();
    MY_BOUND
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((path.clone(), id));
    server.bound.push(Bound { path, id, thread });
}

#[cfg(unix)]
fn serve(listener: UnixListener, path: PathBuf, stop: Arc<AtomicBool>, shared: Arc<Shared>) {
    let _ = listener.set_nonblocking(false);
    for stream in listener.incoming() {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let stream = match stream {
            Ok(s) => s,
            Err(_) => {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                continue;
            }
        };
        let path = path.clone();
        let shared = Arc::clone(&shared);
        let _ = thread::Builder::new()
            .name("rune-term-ipc-conn".to_owned())
            .spawn(move || handle_connection(stream, path, shared));
    }
}

#[cfg(unix)]
fn handle_connection(
    stream: std::os::unix::net::UnixStream,
    socket_path: PathBuf,
    shared: Arc<Shared>,
) {
    let reader_stream = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    let mut reader = BufReader::new(reader_stream);
    let mut writer = BufWriter::new(stream);

    while let Ok(req) = read_message(&mut reader) {
        let Some(req) = req else { break };
        let resp = handle_request(req, &socket_path, &shared);
        if write_message(&mut writer, &resp).is_err() {
            break;
        }
    }
}

#[cfg(unix)]
fn handle_request(req: Request, socket_path: &Path, shared: &Arc<Shared>) -> Response {
    match req {
        Request::Hello(hello) => Response::Hello {
            protocol_version: PROTOCOL_VERSION.max(hello.protocol_version),
            app: Some(app_info(socket_path)),
        },
        Request::Info => Response::Info {
            app: app_info(socket_path),
        },
        Request::ListProfiles => {
            let cfg = ConfigFile::load();
            let default_profile = cfg.default_profile_name().to_owned();
            let mut profiles: Vec<ProfileInfo> = cfg
                .profile_names()
                .map(|name| profile_info(&cfg, name))
                .collect();
            profiles.sort_by(|a, b| a.name.cmp(&b.name));
            Response::Profiles {
                default_profile,
                profiles,
            }
        }
        Request::GetProfile { name } => {
            let cfg = ConfigFile::load();
            let profile = if cfg.profile(&name).is_some() {
                Some(profile_info(&cfg, &name))
            } else {
                None
            };
            Response::Profile { profile }
        }
        Request::ListTabs { .. } | Request::Subscribe { .. } => bridge_to_ui(req, shared),
        Request::Handover { on } => {
            #[cfg(all(unix, feature = "pty"))]
            crate::handover::set_requested(on);
            Response::Handover { on }
        }
        Request::Quit { .. } => bridge_to_ui(req, shared),
    }
}

#[cfg(unix)]
fn bridge_to_ui(req: Request, shared: &Arc<Shared>) -> Response {
    let (tx, rx) = mpsc::sync_channel(1);
    shared.enqueue_control(req, tx);
    match rx.recv_timeout(Duration::from_secs(2)) {
        Ok(resp) => resp,
        Err(_) => Response::Error {
            code: "timeout".to_owned(),
            message: "timed out waiting for UI response".to_owned(),
        },
    }
}

#[cfg(unix)]
fn app_info(socket_path: &Path) -> AppInfo {
    AppInfo {
        name: "rune-term".to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        pid: Some(std::process::id()),
        socket: Some(socket_path.to_path_buf()),
    }
}

#[cfg(unix)]
fn profile_info(cfg: &ConfigFile, name: &str) -> ProfileInfo {
    let is_default = cfg.default_profile_name() == name;
    let profile = cfg.profile(name).cloned().unwrap_or_default();
    let resolved = cfg.resolve_profile(name);
    let (shell_program, shell_args) = match &profile.shell {
        Some(shell) => (shell.program.clone(), shell.args.clone()),
        None => (None, Vec::new()),
    };
    ProfileInfo {
        name: name.to_owned(),
        is_default,
        font_family: profile.font_family,
        font_size: profile.font_size.or(Some(resolved.font_size)),
        theme: profile.theme.or(Some(resolved.theme)),
        backend: resolved.backend,
        shell_program,
        shell_args,
        cwd: profile.cwd.or(resolved.cwd),
    }
}

/// Handle a control request that requires live UI/model state.
/// Called from the UI thread (poll).
pub(crate) fn handle_control_request(model: &mut Model, req: Request) -> Response {
    match req {
        Request::ListTabs { window } => Response::Tabs {
            windows: snapshot_windows(model, window),
        },
        Request::Info => Response::Info {
            app: AppInfo {
                name: "rune-term".to_owned(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
                pid: Some(std::process::id()),
                socket: term_control::default_socket_path(),
            },
        },
        Request::Subscribe { .. } => Response::Error {
            code: "not_implemented".to_owned(),
            message: "event subscription bridge not implemented yet".to_owned(),
        },
        Request::Hello(hello) => Response::Hello {
            protocol_version: PROTOCOL_VERSION.max(hello.protocol_version),
            app: Some(AppInfo {
                name: "rune-term".to_owned(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
                pid: Some(std::process::id()),
                socket: term_control::default_socket_path(),
            }),
        },
        Request::ListProfiles => {
            let cfg = ConfigFile::load();
            let default_profile = cfg.default_profile_name().to_owned();
            let mut profiles: Vec<ProfileInfo> = cfg
                .profile_names()
                .map(|name| profile_info(&cfg, name))
                .collect();
            profiles.sort_by(|a, b| a.name.cmp(&b.name));
            Response::Profiles {
                default_profile,
                profiles,
            }
        }
        Request::GetProfile { name } => {
            let cfg = ConfigFile::load();
            let profile = if cfg.profile(&name).is_some() {
                Some(profile_info(&cfg, &name))
            } else {
                None
            };
            Response::Profile { profile }
        }
        Request::Handover { on } => {
            #[cfg(all(unix, feature = "pty"))]
            crate::handover::set_requested(on);
            Response::Handover { on }
        }
        Request::Quit { window } => match window {
            // One window goes; the rest of the instance keeps running. Its OS
            // window closes too, not just the model entry: a window left open
            // would draw nothing once its entry is gone.
            Some(id) if model.window_ids().len() > 1 && model.windows.contains_key(&id) => {
                if let Some(handle) = model.window_handles.remove(&id) {
                    handle.close();
                }
                model.windows.remove(&id);
                Response::Quit
            }
            Some(id) if !model.windows.contains_key(&id) => Response::Error {
                code: "no_window".to_owned(),
                message: format!("no window {id}"),
            },
            _ => {
                model.shared.push(HostEvent::Quit);
                Response::Quit
            }
        },
    }
}

/// Every window, or only `only`, each with its tabs. Ids are the model's,
/// the primary window's first.
fn snapshot_windows(model: &Model, only: Option<usize>) -> Vec<WindowInfo> {
    let terminal = &model.terminal;
    model
        .windows
        .iter()
        .filter(|(id, _)| only.is_none_or(|only| only == **id))
        .map(|(id, window)| WindowInfo {
            id: format!("window-{id}"),
            active: *id == 0,
            focused: *id == 0,
            tabs: window
                .tabs
                .iter()
                .enumerate()
                .map(|(index, tab)| snapshot_tab(window, terminal, index, tab))
                .collect(),
        })
        .collect()
}

fn snapshot_tab(
    window: &crate::model::Window,
    terminal: &rune_term_core::terminal::Terminal,
    index: usize,
    tab: &crate::chrome::Tab,
) -> TabInfo {
    let panes = collect_panes_in(window, terminal, &tab.root, tab.focused);
    TabInfo {
        id: format!("tab-{}", index + 1),
        index,
        title: tab.title.clone(),
        profile: tab.profile.clone(),
        active: index == window.active,
        panes,
    }
}

/// Panes of a tab. The terminal store has their live geometry; a leaf
/// without a surface keeps the geometry the split gave it.
fn collect_panes_in(
    window: &crate::model::Window,
    terminal: &rune_term_core::terminal::Terminal,
    node: &crate::chrome::Node,
    focused: crate::chrome::LeafId,
) -> Vec<PaneInfo> {
    let mut out = Vec::new();
    collect_panes_inner(window, terminal, node, focused, &mut out);
    out
}

fn collect_panes_inner(
    window: &crate::model::Window,
    terminal: &rune_term_core::terminal::Terminal,
    node: &crate::chrome::Node,
    focused: crate::chrome::LeafId,
    out: &mut Vec<PaneInfo>,
) {
    match node {
        crate::chrome::Node::Leaf(leaf) => {
            let (cols, rows, backend, session, mode) =
                if let Some(host) = terminal.get(leaf.surface) {
                    (
                        host.cols,
                        host.rows,
                        "local".to_owned(),
                        None,
                        host.surface.full_mode(),
                    )
                } else {
                    (leaf.cols, leaf.rows, "local".to_owned(), None, 0)
                };
            out.push(PaneInfo {
                id: format!("pane-{}", leaf.id.0),
                focused: leaf.id == focused,
                cols,
                rows,
                backend,
                session,
                mode,
            });
        }
        crate::chrome::Node::Split { left, right, .. } => {
            collect_panes_inner(window, terminal, left, focused, out);
            collect_panes_inner(window, terminal, right, focused, out);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A listing names every window (or the one asked for), and quitting one
    /// window leaves the others open.
    #[cfg(all(test, not(feature = "pty")))]
    #[test]
    fn a_listing_covers_each_window_and_a_quit_can_take_one() {
        let mut model = crate::model::init();
        crate::delegate::setup(&mut model, std::sync::Arc::new(|| {}));
        let tab = model.tab(0, 0).expect("the tab");
        model.open_window(tab, 38.0);
        let Response::Tabs { windows } =
            handle_control_request(&mut model, Request::ListTabs { window: None })
        else {
            panic!("a listing");
        };
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].id, "window-0");
        assert!(windows[0].active);
        assert_eq!(windows[1].id, "window-1");
        assert!(!windows[1].active);
        let Response::Tabs { windows } =
            handle_control_request(&mut model, Request::ListTabs { window: Some(1) })
        else {
            panic!("a listing");
        };
        assert_eq!(windows.len(), 1, "only the window asked for");
        assert_eq!(windows[0].id, "window-1");
        assert!(matches!(
            handle_control_request(&mut model, Request::Quit { window: Some(1) }),
            Response::Quit
        ));
        assert_eq!(model.window_ids(), vec![0], "the other window stays");
        assert!(matches!(
            handle_control_request(&mut model, Request::Quit { window: Some(9) }),
            Response::Error { .. }
        ));
    }

    #[test]
    fn a_socket_another_instance_took_neither_hangs_the_close_nor_goes_away() {
        let dir = std::env::temp_dir().join(format!("rune-term-ipc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("control.sock");
        let shared = Arc::clone(&crate::model::init().shared);
        let mut first = idle();
        listen(path.clone(), Arc::clone(&shared), &mut first);
        // A second instance binds the same path, which replaces the first one's file.
        let mut second = idle();
        listen(path.clone(), shared, &mut second);
        let (done, closed) = mpsc::channel();
        thread::spawn(move || {
            drop(first);
            let _ = done.send(());
        });
        assert!(
            closed.recv_timeout(Duration::from_secs(2)).is_ok(),
            "closing hung on the socket it no longer owns"
        );
        assert!(path.exists(), "the other instance's socket was removed");
        drop(second);
        assert!(!path.exists(), "the owner removes its own socket");
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn a_live_instance_answers_info_and_a_stale_socket_does_not() {
        let dir = std::env::temp_dir().join(format!("rune-term-live-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("control.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let acceptor = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let req = read_message(&mut reader).unwrap();
            assert!(matches!(req, Some(Request::Info)));
            let mut writer = BufWriter::new(stream);
            write_message(
                &mut writer,
                &Response::Info {
                    app: AppInfo {
                        name: "rune-term".to_owned(),
                        version: "0".to_owned(),
                        pid: None,
                        socket: None,
                    },
                },
            )
            .unwrap();
        });
        assert!(live_instance(&path), "a serving instance is live");
        acceptor.join().unwrap();
        // The listener is gone but its file remains, as after a fast exit.
        assert!(path.exists());
        assert!(!live_instance(&path), "a stale socket reads as not live");
        std::fs::remove_file(&path).unwrap();
        assert!(!live_instance(&path), "no socket at all is not live");
        let _ = std::fs::remove_dir(&dir);
    }
}
