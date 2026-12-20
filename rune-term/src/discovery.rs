//! Hosts found on the local network over mDNS, when the `mdns` feature is
//! built in. A browse runs in the background and the Session menu merges what
//! it found with the hosts a profile, a group or a connect names.

/// The ssh name of a host advertised over mDNS: its name without the root dot.
#[cfg(any(feature = "mdns", test))]
fn ssh_name(hostname: &str) -> Option<String> {
    let name = hostname.trim_end_matches('.').trim();
    (!name.is_empty()).then(|| name.to_owned())
}

#[cfg(feature = "mdns")]
pub(crate) use found::{hosts, set_enabled};

#[cfg(all(feature = "mdns", test))]
pub(crate) use found::seed;

#[cfg(feature = "mdns")]
mod found {
    use std::collections::BTreeMap;
    use std::sync::{Mutex, OnceLock};

    use mdns_sd::{ServiceDaemon, ServiceEvent};

    /// Advertised ssh services by their full name, with the host each names.
    static FOUND: OnceLock<Mutex<BTreeMap<String, String>>> = OnceLock::new();

    fn found() -> &'static Mutex<BTreeMap<String, String>> {
        FOUND.get_or_init(Default::default)
    }

    fn lock() -> std::sync::MutexGuard<'static, BTreeMap<String, String>> {
        found()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The hosts found so far, by name.
    pub(crate) fn hosts() -> Vec<String> {
        let mut hosts: Vec<String> = lock().values().cloned().collect();
        hosts.sort();
        hosts.dedup();
        hosts
    }

    /// The service browsed: ssh hosts announcing themselves.
    const SERVICE: &str = "_ssh._tcp.local.";

    /// The daemon and whether a browse is out.
    struct Mdns {
        daemon: ServiceDaemon,
        browsing: bool,
    }

    static MDNS: OnceLock<Mutex<Option<Mdns>>> = OnceLock::new();

    fn mdns() -> &'static Mutex<Option<Mdns>> {
        MDNS.get_or_init(Default::default)
    }

    /// Starts or stops browsing `_ssh._tcp`. Stopping drops what was found,
    /// so the menu keeps no host from a browse that ended.
    pub(crate) fn set_enabled(on: bool) {
        let mut state = mdns()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !on {
            if let Some(mdns) = state.as_mut() {
                if mdns.browsing {
                    let _ = mdns.daemon.stop_browse(SERVICE);
                    mdns.browsing = false;
                }
            }
            lock().clear();
            return;
        }
        if state.as_ref().is_some_and(|mdns| mdns.browsing) {
            return;
        }
        let daemon = match state.take() {
            Some(mdns) => mdns.daemon,
            None => match ServiceDaemon::new() {
                Ok(daemon) => daemon,
                Err(_) => return,
            },
        };
        let Ok(events) = daemon.browse(SERVICE) else {
            *state = Some(Mdns { daemon, browsing: false });
            return;
        };
        found();
        *state = Some(Mdns { daemon, browsing: true });
        std::thread::Builder::new()
            .name("mdns-ssh".to_owned())
            .spawn(move || {
                while let Ok(event) = events.recv() {
                    match event {
                        ServiceEvent::ServiceResolved(info) => {
                            let Some(name) = super::ssh_name(info.get_hostname()) else {
                                continue;
                            };
                            if is_own(&name) {
                                continue;
                            }
                            lock().insert(info.get_fullname().to_owned(), name);
                        }
                        ServiceEvent::ServiceRemoved(_, fullname) => {
                            lock().remove(&fullname);
                        }
                        _ => {}
                    }
                }
            })
            .ok();
    }

    /// Whether the advertised name is this machine: the same first label.
    fn is_own(name: &str) -> bool {
        let Some(own) = rune_term_core::hyperlink::hostname() else {
            return false;
        };
        let label = |name: &str| name.split('.').next().unwrap_or_default().to_lowercase();
        label(name) == label(&own)
    }

    #[cfg(test)]
    pub(crate) fn seed(fullname: &str, host: &str) {
        lock().insert(fullname.to_owned(), host.to_owned());
    }
}

#[cfg(not(feature = "mdns"))]
pub(crate) fn set_enabled(_on: bool) {}

#[cfg(not(feature = "mdns"))]
pub(crate) fn hosts() -> Vec<String> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_advertised_name_loses_only_the_root_dot() {
        assert_eq!(ssh_name("thalia.local.").as_deref(), Some("thalia.local"));
        assert_eq!(ssh_name("box.").as_deref(), Some("box"));
        assert_eq!(ssh_name("  "), None);
    }
}
