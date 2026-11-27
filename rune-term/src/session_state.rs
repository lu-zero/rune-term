//! Multiplexer sessions to reattach after a restart.

use std::fs;
use std::path::PathBuf;

use etcetera::BaseStrategy;
use serde::{Deserialize, Serialize};

/// One session a tab group was attached to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SavedSession {
    /// `tmux` or `rmux`.
    pub program: String,
    /// The ssh destination, when the session ran on a host.
    pub host: Option<String>,
    /// A multiplexer server other than the default one.
    pub socket: Option<String>,
    /// The session name tmux reported.
    pub session: Option<String>,
    /// How the session was reached: `ssh` or `agent`.
    pub transport: String,
    /// The tab's position when the app closed.
    pub index: usize,
}

fn path() -> Option<PathBuf> {
    let xdg = etcetera::base_strategy::Xdg::new().ok()?;
    Some(xdg.state_dir()?.join("rune-term").join("sessions.json"))
}

/// Remember the sessions so the next launch can attach them again.
pub(crate) fn save(sessions: &[SavedSession]) {
    let Some(path) = path() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let _ = fs::write(path, serde_json::to_string(sessions).unwrap_or_default());
}

/// Take the saved sessions, clearing the file so a restart does not duplicate them.
pub(crate) fn take() -> Vec<SavedSession> {
    let Some(path) = path() else {
        return Vec::new();
    };
    let Ok(text) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    let _ = fs::remove_file(&path);
    serde_json::from_str(&text).unwrap_or_default()
}
