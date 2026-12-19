//! The sessions on ssh hosts and other servers, for the menu. Asking a host takes a round trip
//! the menu cannot wait for, so it shows what the host last said and asks again.

use std::collections::{HashMap, HashSet};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use std::thread;

use super::{Program, Target};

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

/// What one ssh connection asks: a host and the words that reach it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Place {
    host: String,
    ssh: Vec<String>,
}

/// The hosts with a question out, so both programs share one ssh.
static ASKING_HOSTS: Mutex<Option<HashSet<Place>>> = Mutex::new(None);

/// How long after each unreachable answer a host waits before the next ask.
const BACKOFF: [Duration; 5] = [
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(45),
    Duration::from_secs(120),
    Duration::from_secs(300),
];
/// After this many unreachable answers only an explicit ask retries, so a
/// host that is gone costs nothing until the user opens a menu on it.
const PARKED_AFTER: u32 = BACKOFF.len() as u32;

/// What a failing host's backoff knows.
#[derive(Default)]
struct Retry {
    failures: u32,
    next_at: Option<Instant>,
}

/// The backoff of each host that failed last time.
static RETRIES: Mutex<Option<HashMap<Place, Retry>>> = Mutex::new(None);

/// Whether a host may be asked now. A live ask (the user opened a menu) always
/// may, and clears the backoff; a background one waits it out, and gives up
/// once the host is parked.
fn ask_allowed(place: &Place, live: bool) -> bool {
    let mut retries = RETRIES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let retries = retries.get_or_insert_with(HashMap::new);
    if live {
        retries.remove(place);
        return true;
    }
    match retries.get(place) {
        None => true,
        Some(retry) => {
            retry.failures < PARKED_AFTER
                && retry.next_at.is_none_or(|at| at <= Instant::now())
        }
    }
}

/// Records an answer: an unreachable one backs off, any other clears it.
fn note_answer(place: &Place, listed: &Listed) {
    let mut retries = RETRIES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let retries = retries.get_or_insert_with(HashMap::new);
    let Listed::Unreachable(_) = listed else {
        retries.remove(place);
        return;
    };
    let retry = retries.entry(place.clone()).or_default();
    retry.failures += 1;
    let wait = BACKOFF[(retry.failures.saturating_sub(1) as usize).min(BACKOFF.len() - 1)];
    retry.next_at = Some(Instant::now() + wait);
}

/// What the host last said, asking it again unless a question is already out.
pub(crate) fn listing(target: &Target) -> Listed {
    if let Some(peers) = host_peers(target) {
        return listing_host(target, &peers, true);
    }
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

/// The connection a host target is reached by.
fn place_of(target: &Target) -> Place {
    Place {
        host: target.host.clone().unwrap_or_default(),
        ssh: target.ssh.clone(),
    }
}

/// The default-server targets one ssh can ask together, when `target` is one
/// of them. A named server keeps its own connection.
fn host_peers(target: &Target) -> Option<Vec<Target>> {
    let host = target.host.as_ref()?;
    if target.socket.is_some() {
        return None;
    }
    Some(
        [Program::Tmux, Program::Rmux]
            .into_iter()
            .map(|program| Target {
                program,
                host: Some(host.clone()),
                socket: None,
                ssh: target.ssh.clone(),
            })
            .collect(),
    )
}

/// Asks both programs on one host over one ssh, unless that host already has
/// a question out.
fn listing_host(target: &Target, peers: &[Target], live: bool) -> Listed {
    let place = place_of(target);
    if !ask_allowed(&place, live) {
        return cached(target);
    }
    {
        let mut asking = ASKING_HOSTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let asking = asking.get_or_insert_with(HashSet::new);
        if !asking.insert(place.clone()) {
            return cached(target);
        }
    }
    {
        let mut listings = LISTINGS.lock().expect("listings");
        let listings = listings.get_or_insert_with(HashMap::new);
        for peer in peers {
            listings.entry(peer.clone()).or_insert(Entry::Asking);
        }
    }
    let workers = peers.to_vec();
    let asked = place.clone();
    let spawned = thread::Builder::new().spawn(move || {
        let _in_flight = HostInFlight(asked, workers.clone());
        let answers = list_host(&workers);
        let mut listings = LISTINGS.lock().expect("listings");
        if let Some(map) = listings.as_mut() {
            for (target, listed) in answers {
                note_answer(&place_of(&target), &listed);
                map.insert(target, Entry::Answer(listed));
            }
        }
    });
    if spawned.is_err() {
        ASKING_HOSTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_mut()
            .map(|asking| asking.remove(&place));
    }
    cached(target)
}

/// Clears a host's question and any answer still pending when its thread
/// unwinds, so the next call asks again instead of waiting forever.
struct HostInFlight(Place, Vec<Target>);

impl Drop for HostInFlight {
    fn drop(&mut self) {
        ASKING_HOSTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_mut()
            .map(|asking| asking.remove(&self.0));
        let mut listings = LISTINGS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(map) = listings.as_mut() {
            for target in &self.1 {
                if matches!(map.get(target), Some(Entry::Asking)) {
                    map.remove(target);
                }
            }
        }
    }
}

/// The remote script: each program's sessions between record separators, its
/// exit status between two more, so one connection answers every program.
fn script(peers: &[Target]) -> String {
    let mut out = String::new();
    for target in peers {
        out.push_str("printf '\\036'; ");
        out.push_str(target.program.name());
        if let Some(socket) = &target.socket {
            out.push_str(&format!(" -L {socket}"));
        }
        out.push_str(
            " list-sessions -F '#{session_name}' 2>/dev/null; printf '\\036%s\\036' \"$?\";",
        );
    }
    out
}

/// Asks every program on one host in one ssh.
fn list_host(peers: &[Target]) -> HashMap<Target, Listed> {
    let Some(first) = peers.first() else {
        return HashMap::new();
    };
    let refused = |said: String| -> HashMap<Target, Listed> {
        peers
            .iter()
            .map(|target| (target.clone(), Listed::Unreachable(said.clone())))
            .collect()
    };
    let out = first
        .run(&["sh", "-c", &script(peers)])
        .stdin(Stdio::null())
        .output();
    let out = match out {
        Ok(out) => out,
        Err(err) => return refused(err.to_string()),
    };
    if out.status.code() == Some(255) {
        let said = String::from_utf8_lossy(&out.stderr)
            .lines()
            .map(str::trim)
            .rfind(|line| !line.is_empty())
            .unwrap_or("ssh failed")
            .to_owned();
        return refused(said);
    }
    parse(peers, &out.stdout)
}

/// Each program's answer from [`script`]'s output: sessions, then its status.
fn parse(peers: &[Target], stdout: &[u8]) -> HashMap<Target, Listed> {
    let text = String::from_utf8_lossy(stdout);
    let mut fields = text.split('\u{1e}').skip(1);
    let mut answers = HashMap::new();
    for target in peers {
        let (Some(sessions), Some(code)) = (fields.next(), fields.next()) else {
            break;
        };
        let listed = match code.trim() {
            "127" => Listed::Missing,
            _ => Listed::Sessions(sessions.lines().map(str::to_owned).collect()),
        };
        answers.insert(target.clone(), listed);
    }
    answers
}

/// The background ask: like [`listing`], but a host that keeps failing is
/// left alone until a menu asks again.
pub(crate) fn refresh(target: &Target) -> Listed {
    if let Some(peers) = host_peers(target) {
        return listing_host(target, &peers, false);
    }
    listing(target)
}

/// The listing to show for `target`, and whether to ask: a question already
/// out is not asked twice.
fn begin(listings: &mut HashMap<Target, Entry>, target: &Target) -> (Listed, bool) {
    match listings.get_mut(target) {
        Some(Entry::Asking) => (Listed::Asking, false),
        Some(entry @ Entry::Answer(_)) => {
            // The last answer stays on show while the next question is out.
            let listed = entry.listed();
            *entry = Entry::Asking;
            (listed, true)
        }
        None => {
            listings.insert(target.clone(), Entry::Asking);
            (Listed::Asking, true)
        }
    }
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
pub(crate) fn seed(target: &Target, listed: Listed) {
    LISTINGS
        .lock()
        .expect("listings")
        .get_or_insert_with(HashMap::new)
        .insert(target.clone(), Entry::Answer(listed));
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

    fn peers() -> Vec<Target> {
        ["tmux", "rmux"]
            .into_iter()
            .map(|program| Target {
                program: Program::from_name(program).expect("a program"),
                host: Some("box".to_owned()),
                socket: None,
                ssh: Vec::new(),
            })
            .collect()
    }

    #[test]
    fn one_ssh_asks_every_program_and_its_answer_splits() {
        let peers = peers();
        let script = script(&peers);
        assert!(script.contains("tmux list-sessions"), "{script}");
        assert!(script.contains("rmux list-sessions"), "{script}");
        let stdout = b"\x1ework\nplay\n\x1e0\x1e\x1e127\x1e";
        let answers = parse(&peers, stdout);
        assert_eq!(
            answers.get(&peers[0]),
            Some(&Listed::Sessions(vec!["work".to_owned(), "play".to_owned()]))
        );
        assert_eq!(answers.get(&peers[1]), Some(&Listed::Missing));
    }

    #[test]
    fn a_failing_host_backs_off_and_parks_until_asked() {
        let place = Place {
            host: "rune-term-backoff.invalid".to_owned(),
            ssh: Vec::new(),
        };
        assert!(ask_allowed(&place, false), "the first ask");
        note_answer(&place, &Listed::Unreachable("no route".to_owned()));
        assert!(!ask_allowed(&place, false), "the backoff is waited out");
        assert!(ask_allowed(&place, true), "a live ask clears it");
        for _ in 0..PARKED_AFTER {
            note_answer(&place, &Listed::Unreachable("no route".to_owned()));
        }
        assert!(!ask_allowed(&place, false), "a host that kept failing parks");
        assert!(ask_allowed(&place, true), "until a menu asks again");
        note_answer(&place, &Listed::Sessions(Vec::new()));
        assert!(ask_allowed(&place, false), "an answer clears it");
    }

    #[test]
    fn a_default_server_host_shares_one_ssh_and_a_named_server_does_not() {
        let peers = peers();
        let shared = host_peers(&peers[0]).expect("a host group");
        assert_eq!(shared, peers, "both programs are asked together");
        let mut named = peers[0].clone();
        named.socket = Some("work".to_owned());
        assert!(host_peers(&named).is_none(), "a named server asks alone");
        assert!(host_peers(&Target::local(Program::Tmux)).is_none());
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
        assert_eq!(
            begin(&mut listings, &target),
            (Listed::Missing, true),
            "an old answer is asked again and stays on show meanwhile"
        );
        assert_eq!(begin(&mut listings, &target), (Listed::Asking, false));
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
