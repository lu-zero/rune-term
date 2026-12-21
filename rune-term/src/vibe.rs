//! Vibe sessions: what the agent logs under `~/.vibe`, listed for the
//! Session menu, and the tabs that reopen one.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::model::Model;

/// How many sessions the menu lists, newest first. The scan reads only
/// the metas of the kept directories.
const LISTED: usize = 20;

/// How long the scan's answer stands before the menus ask again. A scan
/// reads a bounded set of files, but every rebuild would still repeat it.
const CACHED: Duration = Duration::from_secs(30);

/// One session a `vibe` run logged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Session {
    /// The id a `vibe --resume` takes.
    pub id: String,
    /// The title, auto-generated or manual, when the log carries one.
    pub title: Option<String>,
    /// Where the session ran.
    pub cwd: Option<String>,
    /// The branch the session worked on.
    pub branch: Option<String>,
    /// When the session last wrote, as `YYYY-MM-DDTHH:MM…`.
    pub ended: Option<String>,
}

#[derive(Deserialize)]
struct Meta {
    session_id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    git_branch: Option<String>,
    #[serde(default)]
    end_time: Option<String>,
    #[serde(default)]
    environment: Option<Environment>,
}

#[derive(Deserialize)]
struct Environment {
    #[serde(default)]
    working_directory: Option<String>,
}

static LISTING: Mutex<Option<(Instant, Vec<Session>)>> = Mutex::new(None);

/// Where vibe logs its sessions.
fn sessions_dir() -> Option<PathBuf> {
    let home = etcetera::home_dir().ok()?;
    Some(home.join(".vibe").join("logs").join("session"))
}

/// The sessions the menu lists: the newest directories' metas, newest
/// first. Directories sort by their `session_<timestamp>` prefix, so a
/// name sort is a time sort and only the read metas cost I/O.
pub(crate) fn listing() -> Vec<Session> {
    let mut cached = LISTING.lock().expect("vibe listing");
    if let Some((at, sessions)) = cached.as_ref() {
        if at.elapsed() < CACHED {
            return sessions.clone();
        }
    }
    let sessions = sessions_dir()
        .map(|dir| scan(&dir, LISTED))
        .unwrap_or_default();
    *cached = Some((Instant::now(), sessions.clone()));
    sessions
}

/// Drop the cached listing, so the next menu build rescans.
pub(crate) fn invalidate() {
    *LISTING.lock().expect("vibe listing") = None;
}

/// The listing grouped by working directory: the group holding `current`
/// first, the rest in order of their newest session. Within a group the
/// sessions stay newest-first.
pub(crate) fn grouped(current: Option<&str>) -> Vec<(Option<String>, Vec<Session>)> {
    grouped_from(listing(), current)
}

fn grouped_from(
    sessions: Vec<Session>,
    current: Option<&str>,
) -> Vec<(Option<String>, Vec<Session>)> {
    let mut groups: Vec<(Option<String>, Vec<Session>)> = Vec::new();
    for session in sessions {
        let cwd = session.cwd.clone();
        match groups.iter_mut().find(|(key, _)| *key == cwd) {
            Some((_, items)) => items.push(session),
            None => groups.push((cwd, vec![session])),
        }
    }
    if let Some(current) = current {
        if let Some(at) = groups
            .iter()
            .position(|(key, _)| key.as_deref() == Some(current))
        {
            let group = groups.remove(at);
            groups.insert(0, group);
        }
    }
    groups
}

/// The newest `limit` logged sessions under `dir`, newest first.
fn scan(dir: &Path, limit: usize) -> Vec<Session> {
    let mut dirs: Vec<PathBuf> = match fs::read_dir(dir) {
        Ok(entries) => entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("session_"))
            })
            .collect(),
        Err(_) => return Vec::new(),
    };
    dirs.sort_unstable();
    dirs.reverse();
    dirs.into_iter()
        .filter_map(|session_dir| fs::read_to_string(session_dir.join("meta.json")).ok())
        .filter_map(|text| serde_json::from_str::<Meta>(&text).ok())
        .take(limit)
        .map(|meta| Session {
            id: meta.session_id,
            title: meta.title.filter(|title| !title.is_empty()),
            cwd: meta.environment.and_then(|env| env.working_directory),
            branch: meta.git_branch,
            ended: meta.end_time,
        })
        .collect()
}

/// The menu's label for a session: its title, else its branch, over when
/// it ended. The folder is the submenu's label already.
pub(crate) fn label(session: &Session) -> String {
    let head = session
        .title
        .clone()
        .or_else(|| session.branch.clone())
        .unwrap_or_else(|| "untitled".to_owned());
    let ended = session
        .ended
        .as_deref()
        .and_then(|ended| ended.get(5..10))
        .map(|month_day| month_day.replace('-', "/"));
    match ended {
        Some(ended) => format!("{head} · {ended}"),
        None => head,
    }
}

/// A tab whose pane runs vibe directly: the profile's settings, vibe's
/// arguments, the session's directory.
pub(crate) fn open(model: &mut Model, window: crate::model::WindowId, args: &[String], cwd: Option<&str>) {
    let profile = model.config.default_profile_name().to_owned();
    crate::tabs::open_program(model, window, &profile, "vibe", args, cwd);
    invalidate();
}

/// The session ids the panes of this window already run, from their
/// 7577 records, so the menu does not offer to reopen a live session.
pub(crate) fn open_here(model: &Model) -> Vec<String> {
    model
        .pane_program
        .values()
        .filter_map(|program| program.resume.as_ref())
        .filter_map(|record| {
            record
                .argv
                .iter()
                .position(|arg| arg == "--resume")
                .and_then(|at| record.argv.get(at + 1))
                .cloned()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_session(dir: &Path, name: &str, id: &str, title: &str, cwd: &str) {
        let session = dir.join(name);
        fs::create_dir_all(&session).expect("the session dir");
        fs::write(
            session.join("meta.json"),
            format!(
                r#"{{"session_id":"{id}","title":"{title}","git_branch":"main",
                   "end_time":"2026-08-14T17:48:23+00:00",
                   "environment":{{"working_directory":"{cwd}"}}}}"#
            ),
        )
        .expect("the meta");
    }

    #[test]
    fn the_newest_session_dirs_list_first_up_to_the_cap() {
        let dir = std::env::temp_dir().join(format!("rune-term-vibe-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("the sessions dir");
        for number in 0..(LISTED + 5) {
            write_session(
                &dir,
                &format!("session_202608{number:02}_000000_0000{number}"),
                &format!("id-{number}"),
                "the title",
                "/tmp",
            );
        }
        let sessions = scan(&dir, LISTED);
        assert_eq!(sessions.len(), LISTED);
        assert_eq!(sessions[0].id, format!("id-{}", LISTED + 4));
        assert_eq!(sessions[0].title.as_deref(), Some("the title"));
        assert_eq!(sessions[0].cwd.as_deref(), Some("/tmp"));
        assert_eq!(sessions[0].branch.as_deref(), Some("main"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_session_without_a_meta_is_skipped() {
        let dir = std::env::temp_dir().join(format!("rune-term-vibe-empty-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("session_20260801_000000_00000")).expect("the session dir");
        write_session(
            &dir,
            "session_20260802_000000_00000",
            "id-2",
            "the title",
            "/tmp",
        );
        let sessions = scan(&dir, LISTED);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "id-2");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_label_names_the_title_and_day() {
        let session = Session {
            id: "id".to_owned(),
            title: Some("fix the dot".to_owned()),
            cwd: Some("/Users/lu/Sources/rust/rune-term".to_owned()),
            branch: Some("master".to_owned()),
            ended: Some("2026-08-14T17:48:23+00:00".to_owned()),
        };
        assert_eq!(label(&session), "fix the dot · 08/14");
    }

    #[test]
    fn grouping_puts_the_current_folder_first() {
        let dir =
            std::env::temp_dir().join(format!("rune-term-vibe-grouped-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("the sessions dir");
        write_session(
            &dir,
            "session_20260801_000000_00001",
            "id-1",
            "old",
            "/tmp/other",
        );
        write_session(
            &dir,
            "session_20260802_000000_00002",
            "id-2",
            "new",
            "/tmp/here",
        );
        write_session(
            &dir,
            "session_20260803_000000_00003",
            "id-3",
            "newer",
            "/tmp/here",
        );
        let groups = grouped_from(scan(&dir, LISTED), Some("/tmp/here"));
        let keys: Vec<Option<&str>> = groups.iter().map(|(k, _)| k.as_deref()).collect();
        assert_eq!(keys, vec![Some("/tmp/here"), Some("/tmp/other")]);
        let ids: Vec<&str> = groups[0].1.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["id-3", "id-2"], "newest first inside the group");
        let _ = fs::remove_dir_all(&dir);
    }
}
