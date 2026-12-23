//! One window, one surface, and the seams later changes fill in.
//! The rune-term application: a Rune window over a terminal host.

mod app;
mod chrome;
mod chrome_view;
pub mod cli;
mod closing;
mod delegate;
mod discovery;
mod geometry;
mod grid_pass;
#[cfg(all(unix, feature = "pty"))]
mod handover;
#[cfg(feature = "pty")]
mod link;

/// The TERM children get: Rio's terminfo when it is installed, as a
/// terminal's own PTY would, else xterm's.
#[cfg(feature = "pty")]
pub(crate) fn term_name() -> &'static str {
    let installed = |name| {
        #[cfg(feature = "pty")]
        {
            teletypewriter::terminfo_exists(name)
        }
        #[cfg(not(feature = "pty"))]
        {
            let _ = name;
            false
        }
    };
    if installed("xterm-rio") {
        "xterm-rio"
    } else if installed("rio") {
        "rio"
    } else {
        "xterm-256color"
    }
}
mod menu;
pub use rune_term_core::grid_source;
mod hyperlink;
pub mod icons;
pub use rune_term_core::images;
mod ime;
mod ipc;
pub mod metrics;
mod model;
mod mux;
mod notify;
mod pane_input;
mod reset;
mod resize;
mod scheme;
mod scrollback;
mod search;
mod selection;
#[cfg(feature = "pty")]
mod session_state;
/// TOML configuration loading and resolution.
pub mod settings;
pub mod settings_ui;
mod split;
pub use rune_term_core::surfaces;
mod tabs;
pub mod theme;
mod vibe;

pub use app::{app, run, run_with_rune_args};
pub use chrome::{slot, tab};
pub use delegate::{focus_from_notification, harness, queue_inject, Harness};
pub use metrics::cell_points;
pub use settings::ConfigFile;
