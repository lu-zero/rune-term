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
pub const PROTOCOL_VERSION: u32 = 1;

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
    ListTabs,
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
    Quit,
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

/// The control socket is runtime state: XDG's runtime directory, or the per-user
/// temporary directory where none is set, as on macOS.
pub fn default_socket_path() -> Option<PathBuf> {
    use etcetera::BaseStrategy;
    let xdg = etcetera::base_strategy::Xdg::new().ok()?;
    let dir = xdg.runtime_dir().unwrap_or_else(std::env::temp_dir);
    Some(dir.join("rune-term").join(SOCKET_NAME))
}

/// Name of the short-lived marker used to quit when the control socket is
/// unavailable.
pub const QUIT_MARKER: &str = "quit.request";

/// Name of the file naming the running instance, so a marker left for an
/// earlier instance cannot quit a later one.
pub const INSTANCE_TOKEN: &str = "instance.token";

/// Path of the running instance's token, beside the control socket.
pub fn instance_token_path() -> Option<PathBuf> {
    default_socket_path().map(|socket| socket.with_file_name(INSTANCE_TOKEN))
}

/// Publish the token of the instance starting here.
pub fn publish_instance_token(token: &str) -> std::io::Result<()> {
    let Some(path) = instance_token_path() else {
        return Ok(());
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, token)
}

/// The token of the instance a CLI can see, if one published it.
pub fn instance_token() -> Option<String> {
    let path = instance_token_path()?;
    std::fs::read_to_string(path)
        .ok()
        .map(|token| token.trim().to_owned())
}

/// Leave a quit request for the instance named by its token. The app consumes
/// it off the UI thread, so the CLI works even when the control socket is
/// missing.
pub fn write_quit_request(socket: Option<&std::path::Path>) -> std::io::Result<()> {
    let token = instance_token()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no running instance"))?;
    let socket = match socket.map(PathBuf::from).or_else(default_socket_path) {
        Some(path) => path,
        None => return Ok(()),
    };
    let Some(dir) = socket.parent() else {
        return Ok(());
    };
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join(QUIT_MARKER), token)
}

/// Take a quit request meant for `token`. A marker for another instance is
/// removed and ignored.
pub fn take_quit_request(token: &str) -> bool {
    let Some(path) = default_socket_path().map(|socket| socket.with_file_name(QUIT_MARKER)) else {
        return false;
    };
    let Ok(marker) = std::fs::read_to_string(&path) else {
        return false;
    };
    let _ = std::fs::remove_file(&path);
    marker.trim() == token
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quit_markers_are_scoped_to_their_instance() {
        let socket = default_socket_path().expect("socket path");
        let token_path = instance_token_path().expect("token path");
        std::fs::remove_file(&token_path).ok();
        assert!(write_quit_request(Some(&socket)).is_err(), "no instance");
        publish_instance_token("one").expect("publish token");
        write_quit_request(Some(&socket)).expect("write marker");
        assert!(!take_quit_request("two"), "another instance ignores it");
        publish_instance_token("one").expect("publish token");
        write_quit_request(Some(&socket)).expect("write marker");
        assert!(take_quit_request("one"));
        assert!(!take_quit_request("one"), "taken once");
        std::fs::remove_file(&token_path).ok();
    }
}
