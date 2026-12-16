//! The sessions on ssh hosts and other servers, for the menu. Asking a host takes a round trip
//! the menu cannot wait for, so it shows what the host last said and asks again.

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::Mutex;
use std::thread;

use super::Target;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Listed {
    Asking,
    Sessions(Vec<String>),
    /// ssh could not reach the host or log in, and what it said.
    Unreachable(String),
    /// The host has no such program.
    Missing,
}

/// What the listings know about one host.
enum Entry {
    /// A question is out; its thread writes the answer.
    Asking,
    Answer(Listed),
}

impl Entry {
    fn listed(&self) -> Listed {
        match self {
            Entry::Asking => Listed::Asking,
            Entry::Answer(listed) => listed.clone(),
        }
    }
}

/// The last answer of each host, and the questions out.
static LISTINGS: Mutex<Option<HashMap<Target, Entry>>> = Mutex::new(None);

/// What the host last said, asking it again unless a question is already out.
pub(crate) fn listing(target: &Target) -> Listed {
    let (listed, ask) = {
        let mut listings = LISTINGS.lock().expect("listings");
        begin(listings.get_or_insert_with(HashMap::new), target)
    };
    if !ask {
        return listed;
    }
    let target = target.clone();
    let worker = target.clone();
    let spawned = thread::Builder::new().spawn(move || {
        let _in_flight = InFlight(worker.clone());
        let listed = list(&worker);
        let mut listings = LISTINGS.lock().expect("listings");
        if let Some(map) = listings.as_mut() {
            answer(map, &worker, listed);
        }
    });
    if spawned.is_err() {
        let mut listings = LISTINGS.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some(map) = listings.as_mut() {
            map.remove(&target);
        }
    }
    listed
}

/// The listing to show for `target`, and whether to ask: a question already
/// out is not asked twice.
fn begin(listings: &mut HashMap<Target, Entry>, target: &Target) -> (Listed, bool) {
    if let Some(entry) = listings.get(target) {
        return (entry.listed(), false);
    }
    listings.insert(target.clone(), Entry::Asking);
    (Listed::Asking, true)
}

/// Records a question's answer, unless the target was dropped meanwhile.
fn answer(listings: &mut HashMap<Target, Entry>, target: &Target, listed: Listed) {
    if let Some(entry) = listings.get_mut(target) {
        *entry = Entry::Answer(listed);
    }
}

/// Clears an in-flight question when its thread unwinds, so the next call asks
/// again instead of waiting forever.
struct InFlight(Target);

impl Drop for InFlight {
    fn drop(&mut self) {
        let mut listings = LISTINGS.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some(map) = listings.as_mut() {
            if matches!(map.get(&self.0), Some(Entry::Asking)) {
                map.remove(&self.0);
            }
        }
    }
}

/// What the host last said, asking nothing: a target never asked reads as
/// asking, so a menu shows that until an answer lands.
pub(crate) fn cached(target: &Target) -> Listed {
    LISTINGS
        .lock()
        .expect("listings")
        .as_ref()
        .and_then(|listings| listings.get(target))
        .map_or(Listed::Asking, Entry::listed)
}

/// ssh exits 255 for its own failures, and a remote shell 127 for a missing command.
pub(crate) fn list(target: &Target) -> Listed {
    let out = target
        .command(&["list-sessions", "-F", "#{session_name}"].map(String::from))
        .stdin(Stdio::null())
        .output();
    let out = match out {
        Ok(out) => out,
        Err(err) => return Listed::Unreachable(err.to_string()),
    };
    match out.status.code() {
        Some(255) => Listed::Unreachable(
            String::from_utf8_lossy(&out.stderr)
                .lines()
                .map(str::trim)
                .rfind(|line| !line.is_empty())
                .unwrap_or("ssh failed")
                .to_owned(),
        ),
        Some(127) => Listed::Missing,
        _ => Listed::Sessions(
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(str::to_owned)
                .collect(),
        ),
    }
}

#[cfg(test)]
pub(crate) fn seed(target: &Target, sessions: Vec<String>) {
    LISTINGS
        .lock()
        .expect("listings")
        .get_or_insert_with(HashMap::new)
        .insert(target.clone(), Entry::Answer(Listed::Sessions(sessions)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::Program;

    #[test]
    fn a_host_ssh_cannot_reach_is_unreachable() {
        let target = Target {
            program: Program::Tmux,
            host: Some("rune-term-test.invalid".to_owned()),
            socket: None,
            ssh: Vec::new(),
        };
        let Listed::Unreachable(said) = list(&target) else {
            panic!("reached a host that does not exist");
        };
        assert!(said.contains("rune-term-test.invalid"), "{said}");
    }

    #[test]
    fn a_question_out_is_not_asked_again_and_its_answer_replaces_it() {
        let target = Target {
            program: Program::Tmux,
            host: Some("rune-term-test.invalid".to_owned()),
            socket: None,
            ssh: Vec::new(),
        };
        let mut listings = HashMap::new();
        assert_eq!(begin(&mut listings, &target), (Listed::Asking, true));
        assert_eq!(
            begin(&mut listings, &target),
            (Listed::Asking, false),
            "a second question went out while the first was in flight"
        );
        answer(&mut listings, &target, Listed::Missing);
        assert_eq!(begin(&mut listings, &target), (Listed::Missing, false));
    }

    #[test]
    fn a_question_whose_thread_panics_is_asked_again() {
        let target = Target {
            program: Program::Tmux,
            host: Some("rune-term-panic.invalid".to_owned()),
            socket: None,
            ssh: Vec::new(),
        };
        {
            let mut listings = LISTINGS.lock().expect("listings");
            listings
                .get_or_insert_with(HashMap::new)
                .insert(target.clone(), Entry::Asking);
        }
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _in_flight = InFlight(target.clone());
            panic!("the listing thread");
        }));
        assert!(panicked.is_err());
        let mut listings = LISTINGS.lock().expect("listings");
        let map = listings.as_mut().unwrap();
        assert_eq!(
            begin(map, &target),
            (Listed::Asking, true),
            "the panicked question stayed in flight"
        );
        map.remove(&target);
    }
}
