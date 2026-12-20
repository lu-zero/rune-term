//! Multiplexer sessions to reattach after a restart.

use std::fs;
use std::path::{Path, PathBuf};

use etcetera::BaseStrategy;
use serde::{Deserialize, Serialize};

/// One pane's input modes when the app closed, replayed into its fresh
/// surface on reattach: the multiplexer replays only the pane's current
/// cells, not the escape sequences that set its modes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SavedPaneModes {
    /// The multiplexer's pane id.
    pub pane: u32,
    /// Terminal mode bits, as `Surface::input_modes` reads them.
    pub mode: u32,
    /// Kitty keyboard flags, as `Surface::input_modes` reads them.
    pub kitty: u8,
}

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
    /// The tab's position when the app closed: the restored group's block
    /// starts there.
    pub index: usize,
    /// Whether the group's block in the strip was collapsed.
    #[serde(default)]
    pub collapsed: bool,
    /// Each live pane's input modes when the app closed.
    #[serde(default)]
    pub modes: Vec<SavedPaneModes>,
    /// Each pane's title and status records when the app closed.
    #[serde(default)]
    pub texts: Vec<crate::mux::PaneText>,
    /// The ssh options the profile adds, before the host.
    #[serde(default)]
    pub ssh: Vec<String>,
    /// The profile the group was opened with, so its font, theme and close
    /// behavior come back.
    #[serde(default)]
    pub profile: Option<String>,
    /// tmux windows whose tabs were hidden, so they stay hidden.
    #[serde(default)]
    pub hidden: Vec<u32>,
    /// The tmux window whose tab was active, if one of the group's was.
    #[serde(default)]
    pub active: Option<u32>,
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

/// Take the saved sessions, setting the file aside so a restart does not
/// duplicate them while the restore runs. [`finish`] ends the set-aside; a
/// crash leaves it, and the next start drops it rather than attaching twice.
pub(crate) fn take() -> Vec<SavedSession> {
    path().map_or_else(Vec::new, |path| take_at(&path))
}

fn take_at(path: &Path) -> Vec<SavedSession> {
    let restoring = path.with_extension("restoring");
    let _ = fs::remove_file(&restoring);
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let _ = fs::rename(path, &restoring);
    serde_json::from_str(&text).unwrap_or_default()
}

/// The restore is over, however it went: what it could not attach is saved
/// again, and the set-aside copy goes.
pub(crate) fn finish() {
    if let Some(path) = path() {
        let _ = fs::remove_file(path.with_extension("restoring"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_session_from_before_modes_were_saved_still_reads() {
        let old = r#"{"program":"tmux","host":"thalia","socket":null,"session":"s","transport":"ssh","index":0}"#;
        let saved: SavedSession = serde_json::from_str(old).expect("the old format reads");
        assert!(saved.modes.is_empty());
        assert!(saved.texts.is_empty());
        assert!(!saved.collapsed);
        assert!(saved.profile.is_none());
        assert!(saved.hidden.is_empty());
        assert!(saved.active.is_none());
    }

    fn one() -> SavedSession {
        let status = crate::chrome::TabStatus {
            title: "rerun".into(),
            subtitle: "working · maki".into(),
            indicator: "working".into(),
            color: Some(0xFF_95_00),
            detail: "busy".into(),
        };
        SavedSession {
            program: "tmux".into(),
            host: Some("thalia".into()),
            socket: None,
            session: Some("s".into()),
            transport: "ssh".into(),
            index: 0,
            collapsed: true,
            modes: Vec::new(),
            texts: vec![crate::mux::PaneText {
                pane: 3,
                title: "rerun".into(),
                status: Some(status.clone()),
                nested: Some(("3".into(), status)),
            }],
            ssh: vec!["-A".into()],
            profile: Some("Work".into()),
            hidden: vec![1],
            active: Some(3),
        }
    }

    #[test]
    fn a_saved_pane_text_round_trips() {
        let session = one();
        let text = serde_json::to_string(&session).expect("serializes");
        let back: SavedSession = serde_json::from_str(&text).expect("reads back");
        assert_eq!(back, session);
    }

    /// Taking sets the file aside instead of deleting it: a restore that
    /// crashes must not reattach everything next time, and one that runs must
    /// not lose the sessions it could not attach.
    #[test]
    fn taking_sets_the_sessions_aside_until_finished() {
        let dir = std::env::temp_dir().join(format!("rune-term-sessions-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("sessions.json");
        fs::write(&path, serde_json::to_string(&[one()]).expect("json")).expect("write");
        assert_eq!(take_at(&path), vec![one()]);
        assert!(!path.exists(), "the file is set aside");
        assert!(
            path.with_extension("restoring").exists(),
            "not deleted while the restore runs"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
