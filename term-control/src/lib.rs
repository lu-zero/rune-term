//! Versioned control protocol types for rune-term IPC and CLI.
//!
//! This crate defines the shared object model and read/query-oriented
//! request/response/event shapes used by the local control surface.
//! Transport, authentication/policy, and GUI integration live elsewhere.

use serde::{Deserialize, Serialize};

pub mod codec;
pub mod transport;
use std::path::PathBuf;

/// Protocol/API version for the control surface.
pub const PROTOCOL_VERSION: u32 = 2;

/// Default socket name within the runtime/config directory.
pub const SOCKET_NAME: &str = "control.sock";

/// Handshake message naming the client and the version it speaks.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Hello {
    /// Version the client speaks.
    pub protocol_version: u32,
    /// Client identifier (e.g. "rune-term-ctl").
    pub client: String,
}

/// Read and query requests the control surface answers.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    /// Handshake/capability discovery.
    Hello(Hello),
    /// List configured profiles (available without live GUI state).
    ListProfiles,
    /// Show one profile by name.
    GetProfile {
        /// Name of the profile to show.
        name: String,
    },
    /// List windows/tabs/panes from a running instance (IPC).
    ListTabs {
        /// Show only this window, by id; every window when `None`.
        window: Option<usize>,
    },
    /// Basic runtime/app info from a running instance (IPC).
    Info,
    /// Subscribe to read-only events (IPC).
    Subscribe {
        /// Event kinds to subscribe to.
        events: Vec<EventKind>,
    },
    /// Ask the running instance to hand its local shells to keepers when it
    /// exits; the flip is recorded for the next launch.
    Handover {
        /// Whether to hand local shells to keepers on exit.
        on: bool,
    },
    /// Ask the running instance to quit, running its exit hooks.
    Quit {
        /// Quit this window only, by id; the whole instance when `None`.
        window: Option<usize>,
    },
}

/// Answer to a [`Request`], or why it failed.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    /// Handshake answer.
    Hello {
        /// Version the server speaks.
        protocol_version: u32,
        /// App info when the server is live.
        app: Option<AppInfo>,
    },
    /// Configured profiles.
    Profiles {
        /// Profile used when none is named.
        default_profile: String,
        /// Profiles by name.
        profiles: Vec<ProfileInfo>,
    },
    /// A profile, or `None` when the name is unknown.
    Profile {
        /// The named profile.
        profile: Option<ProfileInfo>,
    },
    /// Windows from a running instance.
    Tabs {
        /// Windows, each with its tabs.
        windows: Vec<WindowInfo>,
    },
    /// Runtime app info.
    Info {
        /// The running app.
        app: AppInfo,
    },
    /// Event kinds the server will send.
    Subscribed {
        /// Subscribed event kinds.
        events: Vec<EventKind>,
    },
    /// The recorded handover setting.
    Handover {
        /// Whether the flip is on.
        on: bool,
    },
    /// The quit request was accepted.
    Quit,
    /// A refused or failed request.
    Error {
        /// Machine-readable error code.
        code: String,
        /// Human-readable reason.
        message: String,
    },
}

/// Events a subscriber can ask for.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    /// A tab was opened.
    TabCreated,
    /// A tab was closed.
    TabClosed,
    /// Focus moved to a tab.
    TabFocused,
    /// A tab's title changed.
    TitleChanged,
    /// A tab rang its bell.
    Bell,
    /// A tab's shell exited.
    Exited,
}

/// A subscribed event with the tab or window it concerns.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// A tab was opened.
    TabCreated {
        /// The tab that opened.
        tab: TabInfo,
    },
    /// A tab was closed.
    TabClosed {
        /// The closed tab's id.
        tab_id: String,
    },
    /// Focus moved to a tab.
    TabFocused {
        /// Window holding the tab.
        window_id: String,
        /// Position of the tab in the strip.
        tab_index: usize,
    },
    /// A tab's title changed.
    TitleChanged {
        /// The tab whose title changed.
        tab_id: String,
        /// The new title.
        title: String,
    },
    /// A tab rang its bell.
    Bell {
        /// The tab that rang.
        tab_id: String,
    },
    /// A tab's shell exited.
    Exited {
        /// The tab that exited.
        tab_id: String,
        /// Exit code, when the shell reported one.
        code: Option<i32>,
    },
}

/// Identity of the running app.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct AppInfo {
    /// Application name.
    pub name: String,
    /// Application version.
    pub version: String,
    /// Process id when known.
    pub pid: Option<u32>,
    /// Control socket in use.
    pub socket: Option<PathBuf>,
}

/// One window and its tabs.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct WindowInfo {
    /// Window id.
    pub id: String,
    /// Whether it is the window the user is looking at, out of the app's
    /// several.
    pub active: bool,
    /// Whether the window has focus.
    pub focused: bool,
    /// Tabs in the window.
    pub tabs: Vec<TabInfo>,
}

/// One tab and its panes.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct TabInfo {
    /// Tab id.
    pub id: String,
    /// Position in the tab strip.
    pub index: usize,
    /// Shown title.
    pub title: String,
    /// Profile the tab was opened with.
    pub profile: String,
    /// Whether the tab is selected.
    pub active: bool,
    /// Panes in the tab.
    pub panes: Vec<PaneInfo>,
}

/// One pane and its grid.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PaneInfo {
    /// Pane id.
    pub id: String,
    /// Whether the pane has focus.
    pub focused: bool,
    /// Grid columns.
    pub cols: u16,
    /// Grid rows.
    pub rows: u16,
    /// Backend kind.
    pub backend: String,
    /// Backend/session identity when attached to a multiplexer.
    pub session: Option<String>,
    /// Live terminal mode bits, for diagnosing input routing.
    pub mode: u32,
}

/// A configured profile as the control surface reports it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ProfileInfo {
    /// Profile name.
    pub name: String,
    /// Whether this is the default profile.
    pub is_default: bool,
    /// Font family override.
    pub font_family: String,
    /// Font size override in points.
    pub font_size: Option<f32>,
    /// Theme override.
    pub theme: Option<String>,
    /// Backend kind.
    pub backend: String,
    /// Shell program, when set.
    pub shell_program: Option<String>,
    /// Arguments passed to the shell.
    pub shell_args: Vec<String>,
    /// Starting directory.
    pub cwd: Option<String>,
}

/// The directory holding the control sockets: XDG's runtime directory, or the
/// per-user temporary directory where none is set, as on macOS.
pub fn socket_dir() -> Option<PathBuf> {
    use etcetera::BaseStrategy;
    let xdg = etcetera::base_strategy::Xdg::new().ok()?;
    let dir = xdg.runtime_dir().unwrap_or_else(std::env::temp_dir);
    Some(dir.join("rune-term"))
}

/// The well-known control socket, owned by at most one live instance: the one
/// that found it free at startup. `rune-term-ctl` targets it by default.
pub fn default_socket_path() -> Option<PathBuf> {
    socket_dir().map(|dir| dir.join(SOCKET_NAME))
}

/// One instance's own socket, named by its pid: no other live instance can hold
/// that name, so instances never steal each other's socket.
pub fn instance_socket_path(pid: u32) -> Option<PathBuf> {
    socket_dir().map(|dir| dir.join(format!("control-{pid}.sock")))
}

/// Every control socket file in the directory, sorted by name.
pub fn list_socket_paths() -> Vec<PathBuf> {
    let Some(dir) = socket_dir() else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("sock"))
        .collect();
    out.sort();
    out
}

/// Name of the short-lived marker used to quit when the control socket is
/// unavailable.
pub const QUIT_MARKER: &str = "quit.request";

/// Name of the file naming the default socket's instance, so a marker left for
/// an earlier instance cannot quit a later one.
pub const INSTANCE_TOKEN: &str = "instance.token";

/// Path of the default socket's instance token.
pub fn instance_token_path() -> Option<PathBuf> {
    default_socket_path().map(|socket| socket.with_file_name(INSTANCE_TOKEN))
}

/// Path of the token file beside a given socket, naming the instance that
/// bound it.
pub fn token_path_for(socket: &std::path::Path) -> PathBuf {
    let name = socket
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("control");
    socket.with_file_name(format!("{name}.token"))
}

/// Publish `token` beside `socket` (and as the default instance token when
/// `socket` is the well-known one).
pub fn publish_token_for(socket: &std::path::Path, token: &str) -> std::io::Result<()> {
    if let Some(dir) = socket.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(token_path_for(socket), token)?;
    if default_socket_path().is_some_and(|default| default == socket) {
        publish_instance_token(token)?;
    }
    Ok(())
}

/// Publish the token of the instance starting here as the default instance.
pub fn publish_instance_token(token: &str) -> std::io::Result<()> {
    let Some(path) = instance_token_path() else {
        return Ok(());
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, token)
}

/// The token beside `socket`, if that instance published one.
pub fn token_for(socket: &std::path::Path) -> Option<String> {
    std::fs::read_to_string(token_path_for(socket))
        .ok()
        .map(|token| token.trim().to_owned())
}

/// The token of the default instance a CLI can see, if one published it.
pub fn instance_token() -> Option<String> {
    let path = instance_token_path()?;
    std::fs::read_to_string(path)
        .ok()
        .map(|token| token.trim().to_owned())
}

/// Leave a quit request for the instance named by the token beside `socket`
/// (the default instance's token when `socket` is none or the well-known one).
/// The app consumes it off the UI thread, so the CLI works even when the
/// control socket is missing.
pub fn write_quit_request(socket: Option<&std::path::Path>) -> std::io::Result<()> {
    let socket = match socket.map(PathBuf::from).or_else(default_socket_path) {
        Some(path) => path,
        None => return Ok(()),
    };
    let token = token_for(&socket)
        .or_else(instance_token)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no running instance"))?;
    let Some(dir) = socket.parent() else {
        return Ok(());
    };
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join(QUIT_MARKER), token)
}

/// Take a quit request meant for `token`. A marker for another instance is left
/// for it: with several instances watching, removing a foreign marker could
/// eat it before its instance reads it.
pub fn take_quit_request(token: &str) -> bool {
    let Some(path) = socket_dir().map(|dir| dir.join(QUIT_MARKER)) else {
        return false;
    };
    let Ok(marker) = std::fs::read_to_string(&path) else {
        return false;
    };
    if marker.trim() == token {
        let _ = std::fs::remove_file(&path);
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quit_markers_are_scoped_to_their_instance() {
        // A private runtime dir: a live instance's tokens in the real one
        // would answer for it here.
        let dir = std::env::temp_dir().join(format!("rune-term-quit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let old = std::env::var_os("XDG_RUNTIME_DIR");
        std::env::set_var("XDG_RUNTIME_DIR", &dir);
        let socket = default_socket_path().expect("socket path");
        let marker = socket_dir().expect("dir").join(QUIT_MARKER);
        assert!(write_quit_request(Some(&socket)).is_err(), "no instance");
        publish_instance_token("one").expect("publish token");
        write_quit_request(Some(&socket)).expect("write marker");
        assert!(!take_quit_request("two"), "another instance ignores it");
        assert!(
            marker.exists(),
            "a foreign take leaves the marker for its instance"
        );
        assert!(take_quit_request("one"));
        assert!(!take_quit_request("one"), "taken once");
        match old {
            Some(value) => std::env::set_var("XDG_RUNTIME_DIR", value),
            None => std::env::remove_var("XDG_RUNTIME_DIR"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn instance_sockets_are_pid_named_and_tokens_sit_beside_them() {
        let own = instance_socket_path(4242).expect("path");
        assert!(
            own.ends_with("control-4242.sock"),
            "pid-named: {}",
            own.display()
        );
        let dir = std::env::temp_dir().join(format!("rune-term-tokens-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("control-4242.sock");
        publish_token_for(&sock, "4242-7").expect("publish beside the socket");
        assert_eq!(token_for(&sock).as_deref(), Some("4242-7"));
        assert!(token_path_for(&sock).ends_with("control-4242.sock.token"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
