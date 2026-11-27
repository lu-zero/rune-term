//! Terminal-specific glyphs for tabs, profiles and status rows.
//!
//! These use Rune's `Icon` SVG primitives, so they inherit the current text
//! colour. General glyphs (check, close, search, copy, folders) come from
//! `rune_kit::tokens::glyphs`; only the ones that name terminal concepts live
//! here.

use rune::Icon;

/// A prompt: a larger-than and a ruled input line.
pub static TERMINAL: Icon = Icon {
    name: "rune-term-terminal",
    view: 16.0,
    body: r#"<path d="M2.5 4.5 6 8 2.5 11.5" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/><path d="M7.5 11.5H13.5" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/>"#,
};

/// A multiplexer session: stacked panes in a frame.
pub static SESSION: Icon = Icon {
    name: "rune-term-session",
    view: 16.0,
    body: r#"<rect x="2" y="2.5" width="12" height="11" rx="2" fill="none" stroke="currentColor" stroke-width="1.3"/><path d="M2 6.5H14M8 6.5V13.5" fill="none" stroke="currentColor" stroke-width="1.1"/>"#,
};

/// A remote host: a small server stack.
pub static HOST: Icon = Icon {
    name: "rune-term-host",
    view: 16.0,
    body: r#"<rect x="2.5" y="2" width="11" height="5" rx="1.3" fill="none" stroke="currentColor" stroke-width="1.3"/><rect x="2.5" y="9" width="11" height="5" rx="1.3" fill="none" stroke="currentColor" stroke-width="1.3"/><circle cx="5" cy="4.5" r="0.9" fill="currentColor"/><circle cx="5" cy="11.5" r="0.9" fill="currentColor"/>"#,
};

/// A split pane: one divider between two cells.
pub static SPLIT: Icon = Icon {
    name: "rune-term-split",
    view: 16.0,
    body: r#"<rect x="2" y="2.5" width="12" height="11" rx="2" fill="none" stroke="currentColor" stroke-width="1.3"/><path d="M8 2.5V13.5" fill="none" stroke="currentColor" stroke-width="1.3"/>"#,
};

/// A bell for an urgent tab or pane.
pub static BELL: Icon = Icon {
    name: "rune-term-bell",
    view: 16.0,
    body: r#"<path d="M8 2.5a3.2 3.2 0 0 0-3.2 3.2V9L3.5 11h9L11.2 9V5.7A3.2 3.2 0 0 0 8 2.5Z" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round"/><path d="M6.5 12.8a1.5 1.5 0 0 0 3 0" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round"/>"#,
};

/// A profile: a person and a terminal caret.
pub static PROFILE: Icon = Icon {
    name: "rune-term-profile",
    view: 16.0,
    body: r#"<circle cx="6.5" cy="5" r="2.4" fill="none" stroke="currentColor" stroke-width="1.3"/><path d="M2.5 13c.4-2.4 2-3.7 4-3.7 1.3 0 2.4.4 3.2 1.3" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round"/><path d="M10 9.5l2.2 1.8L10 13.1" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"/>"#,
};
