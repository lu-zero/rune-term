//! A close that would end a running program asks first. A shell at its prompt
//! closes without asking, as in WezTerm.

use rune::Tx;
use term_vt::SurfaceId;

use crate::chrome::TabGroupId;
use crate::model::Model;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Close {
    /// A pane of a tab that has others.
    Pane(SurfaceId),
    /// A tab and every pane in it, by one of its surfaces: a dialog can be open
    /// while the strip changes, so an index could name another tab by then.
    Tab(SurfaceId),
    /// A session's tab, hidden, which ends nothing.
    Hide {
        group: TabGroupId,
        window: u32,
    },
    SessionPane {
        group: TabGroupId,
        pane: u32,
    },
    SessionWindow {
        group: TabGroupId,
        window: u32,
    },
}

/// A close's question, from the request to the user's answer. A newer request
/// replaces the whole state, so an answer for an older one finds nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PendingClose {
    /// The programs that would end are still being asked for.
    Asking(Close),
    /// They are known, and the dialog waits on Close or Cancel. The window is
    /// the one that asked, so both buttons act there.
    Confirm {
        window: crate::model::WindowId,
        close: Close,
        running: Vec<String>,
    },
}

impl PendingClose {
    pub(crate) fn close(&self) -> Close {
        match self {
            PendingClose::Asking(close) => *close,
            PendingClose::Confirm { close, .. } => *close,
        }
    }
}

impl Close {
    pub(crate) fn group(&self) -> Option<TabGroupId> {
        match self {
            Close::Hide { group, .. }
            | Close::SessionPane { group, .. }
            | Close::SessionWindow { group, .. } => Some(*group),
            Close::Pane(_) | Close::Tab(_) => None,
        }
    }
}

/// Forget the pending closes whose target `gone` says is no longer there.
pub(crate) fn forget(model: &mut Model, gone: impl Fn(Close) -> bool) {
    for window in model.windows.values_mut() {
        if window.closing.as_ref().is_some_and(|pending| gone(pending.close())) {
            window.closing = None;
        }
    }
}

/// A pane whose command is one of these is at its prompt, or close enough.
pub(crate) fn is_shell(name: &str) -> bool {
    const SHELLS: [&str; 12] = [
        "bash", "zsh", "sh", "fish", "dash", "ksh", "mksh", "tcsh", "csh", "nu", "elvish", "xonsh",
    ];
    SHELLS.contains(&name.trim_start_matches('-'))
}

/// Closing tab `index` as a whole.
pub(crate) fn tab(model: &Model, window: crate::model::WindowId, index: usize) -> Option<Close> {
    let tab = model.tab(window, index)?;
    match (tab.group, tab.window) {
        (Some(group), Some(window)) => Some(Close::Hide { group, window }),
        _ => crate::tabs::surfaces_of(&tab.root)
            .first()
            .copied()
            .map(Close::Tab),
    }
}

fn index_of(model: &Model, window: crate::model::WindowId, close: Close) -> Option<usize> {
    model
        .window(window)?
        .tabs
        .iter()
        .position(|tab| match close {
            Close::Tab(id) => crate::tabs::surfaces_of(&tab.root).contains(&id),
            Close::Hide { group, window: mux } => {
                tab.group == Some(group) && tab.window == Some(mux)
            }
            _ => false,
        })
}

pub(crate) fn request(
    model: &mut Model,
    window: crate::model::WindowId,
    close: Close,
    tx: &mut Tx,
) {
    if !model.config.settings.confirm_close {
        perform(model, window, close, tx);
        return;
    }
    if matches!(
        model.window(window).and_then(|w| w.closing.as_ref()),
        Some(PendingClose::Asking(asked)) if *asked == close
    ) {
        return;
    }
    if let Some(w) = model.window_mut(window) {
        w.closing = Some(PendingClose::Asking(close));
    }
    let running = match close {
        Close::Pane(id) => model.shared.running(id).into_iter().collect(),
        Close::Tab(_) => {
            match index_of(model, window, close).and_then(|index| model.tab(window, index)) {
                Some(tab) => crate::tabs::surfaces_of(&tab.root)
                    .into_iter()
                    .filter_map(|id| model.shared.running(id))
                    .collect(),
                None => Vec::new(),
            }
        }
        Close::Hide { .. } => Vec::new(),
        Close::SessionPane { .. } | Close::SessionWindow { .. } => {
            crate::mux::ask_running(model, window, close);
            return;
        }
    };
    answered(model, window, close, running, tx);
}

/// What `close` would end, applied to the window that asked for it. An answer
/// for a close no window is still asking is stale or superseded, and dropped.
pub(crate) fn answered(
    model: &mut Model,
    window: crate::model::WindowId,
    close: Close,
    running: Vec<String>,
    tx: &mut Tx,
) -> bool {
    let asking = matches!(
        model.window(window).and_then(|w| w.closing.as_ref()),
        Some(PendingClose::Asking(asked)) if *asked == close
    );
    if !asking {
        return false;
    }
    if running.is_empty() {
        if let Some(w) = model.window_mut(window) {
            w.closing = None;
        }
        perform(model, window, close, tx);
    } else if let Some(w) = model.window_mut(window) {
        w.closing = Some(PendingClose::Confirm {
            window,
            close,
            running,
        });
    }
    true
}

pub(crate) fn confirm(
    model: &mut Model,
    window: crate::model::WindowId,
    tx: &mut Tx,
) {
    let Some(PendingClose::Confirm {
        window: at, close, ..
    }) = model.window(window).and_then(|w| w.closing.as_ref())
    else {
        return;
    };
    if *at != window {
        return;
    }
    let close = *close;
    if let Some(w) = model.window_mut(window) {
        w.closing = None;
    }
    perform(model, window, close, tx);
}

fn perform(model: &mut Model, window: crate::model::WindowId, close: Close, tx: &mut Tx) {
    match close {
        Close::Pane(id) => {
            crate::delegate::drop_closed(model, id, tx);
        }
        Close::Tab(_) | Close::Hide { .. } => {
            if let Some(index) = index_of(model, window, close) {
                crate::tabs::close(model, window, index, tx);
            }
        }
        Close::SessionPane { .. } | Close::SessionWindow { .. } => crate::mux::kill(model, close),
    }
}

#[cfg(all(test, not(feature = "pty")))]
mod tests {
    use super::*;
    use crate::model;

    fn host() -> Model {
        let mut model = model::init();
        crate::delegate::setup(&mut model, std::sync::Arc::new(|| {}));
        model
    }

    fn pending(model: &Model, window: crate::model::WindowId) -> Option<PendingClose> {
        model.window(window)?.closing.clone()
    }

    #[test]
    fn a_stale_answer_does_not_reopen_a_cancelled_close() {
        let mut model = host();
        let mut tx = Tx::default();
        let close = Close::SessionPane {
            group: TabGroupId(9),
            pane: 1,
        };
        request(&mut model, 0, close, &mut tx);
        assert_eq!(pending(&model, 0), Some(PendingClose::Asking(close)));
        model.window_mut(0).unwrap().closing = None;
        assert!(!answered(&mut model, 0, close, vec!["vim".to_owned()], &mut tx));
        assert_eq!(pending(&model, 0), None);
    }

    #[test]
    fn a_second_request_supersedes_the_first() {
        let mut model = host();
        let mut tx = Tx::default();
        let first = Close::SessionPane {
            group: TabGroupId(9),
            pane: 1,
        };
        let second = Close::SessionWindow {
            group: TabGroupId(9),
            window: 2,
        };
        request(&mut model, 0, first, &mut tx);
        request(&mut model, 0, second, &mut tx);
        assert_eq!(pending(&model, 0), Some(PendingClose::Asking(second)));
        assert!(!answered(&mut model, 0, first, vec!["vim".to_owned()], &mut tx));
        assert_eq!(pending(&model, 0), Some(PendingClose::Asking(second)));
        assert!(answered(
            &mut model,
            0,
            second,
            vec!["vim".to_owned()],
            &mut tx
        ));
        assert_eq!(
            pending(&model, 0),
            Some(PendingClose::Confirm {
                window: 0,
                close: second,
                running: vec!["vim".to_owned()],
            })
        );
    }

    #[test]
    fn a_request_asks_before_it_closes() {
        let mut model = host();
        let close = Close::SessionPane {
            group: TabGroupId(9),
            pane: 1,
        };
        request(&mut model, 0, close, &mut Tx::default());
        assert_eq!(pending(&model, 0), Some(PendingClose::Asking(close)));
        // A second click for the same close keeps the first ask.
        request(&mut model, 0, close, &mut Tx::default());
        assert_eq!(pending(&model, 0), Some(PendingClose::Asking(close)));
    }

    #[test]
    fn a_close_in_the_second_window_closes_that_window_s_tab() {
        let mut model = host();
        let other = model.open_window(model.tab(0, 0).expect("the tab"), 38.0);
        crate::tabs::open(&mut model, other);
        let close = tab(&model, other, 1).expect("a tab");
        let first = model.window(0).unwrap().tabs.len();
        model.window_mut(other).unwrap().closing = Some(PendingClose::Asking(close));
        assert!(answered(
            &mut model,
            other,
            close,
            Vec::new(),
            &mut Tx::default()
        ));
        assert_eq!(model.window(other).unwrap().tabs.len(), 1);
        assert_eq!(model.window(0).unwrap().tabs.len(), first);
    }

    #[test]
    fn an_answer_lands_on_the_window_that_asked() {
        let mut model = host();
        let other = model.open_window(model.tab(0, 0).expect("the tab"), 38.0);
        let close = Close::SessionPane {
            group: TabGroupId(9),
            pane: 1,
        };
        model.window_mut(other).unwrap().closing = Some(PendingClose::Asking(close));
        // Window 0's turn applies the answer window 1 is waiting for.
        assert!(answered(
            &mut model,
            other,
            close,
            vec!["vim".to_owned()],
            &mut Tx::default()
        ));
        assert_eq!(pending(&model, 0), None);
        assert_eq!(
            pending(&model, other),
            Some(PendingClose::Confirm {
                window: other,
                close,
                running: vec!["vim".to_owned()],
            })
        );
    }

    #[test]
    fn a_confirm_acts_on_the_window_it_carries() {
        let mut model = host();
        let other = model.open_window(model.tab(0, 0).expect("the tab"), 38.0);
        crate::tabs::open(&mut model, other);
        let close = tab(&model, other, 1).expect("a tab");
        model.window_mut(other).unwrap().closing = Some(PendingClose::Confirm {
            window: other,
            close,
            running: vec!["vim".to_owned()],
        });
        confirm(&mut model, other, &mut Tx::default());
        assert_eq!(model.window(other).unwrap().tabs.len(), 1);
        assert_eq!(model.window(0).unwrap().tabs.len(), 1);
    }
}
