//! Local selection.

#[allow(unused_imports)]
pub use rune_term_core::selection::{kind, tint, Tint};

use rune::{ClipboardContent, Tx};

use crate::model::Model;

/// Copy the selection onto Rune's clipboard. An empty selection writes nothing.
pub fn copy(model: &Model, tx: &mut Tx) {
    let Some(text) = model
        .terminal
        .focus_primary()
        .and_then(|host| host.surface.selection_text())
        .filter(|text| !text.is_empty())
    else {
        return;
    };
    tx.copy(text);
}

/// A user paste. `Surface::paste` encodes it; a paste that could run as
/// Enter waits for confirmation only when `confirm_paste` is on, and one
/// that could close a bracket always waits.
pub fn on_paste(model: &mut Model, text: &str, tx: &mut Tx) {
    let Some(mark) = model.terminal.focus_primary().map(|host| host.mark) else {
        return;
    };
    on_paste_to(model, mark, text, tx);
}

/// The same paste, into the pane at `mark` rather than the focused one.
pub fn on_paste_to(model: &mut Model, mark: u32, text: &str, tx: &mut Tx) {
    if text.is_empty() {
        return;
    }
    let confirm = model.config.settings.confirm_paste;
    let Some(host) = model.terminal.by_mark_mut(mark) else {
        return;
    };
    // A paste that could run as Enter asks first unless the setting says
    // not to; one carrying a bracketed-paste end always does.
    let safe =
        host.surface.paste_is_safe(text) || (!confirm && !term_vt::paste::holds_bracket_end(text));
    if safe {
        host.surface.paste(text);
        tx.live_only();
    } else {
        let window = crate::model::window_id(tx.window_key()).unwrap_or(0);
        if let Some(w) = model.window_mut(window) {
            w.pending_paste = Some((mark, text.to_owned()));
        }
    }
}

/// A paste carries the clipboard's text. An image alone pastes nothing: no
/// program reads an image sequence from its input, so there is nothing to send.
pub fn on_paste_content(model: &mut Model, content: &ClipboardContent, tx: &mut Tx) {
    on_paste(model, content.text(), tx);
}

/// Send the paste the user confirmed, to the pane that received it.
pub fn confirm_paste(model: &mut Model, tx: &mut Tx) {
    let window = crate::model::window_id(tx.window_key()).unwrap_or(0);
    if let Some((mark, text)) = model.window_mut(window).and_then(|w| w.pending_paste.take()) {
        if let Some(host) = model.terminal.by_mark_mut(mark) {
            host.surface.paste(text);
        }
    }
    tx.live_only();
}

#[cfg(all(test, not(feature = "pty")))]
mod tests {
    use super::*;
    use crate::delegate;
    use crate::grid_source::SurfaceGrid;
    use crate::model;
    use rune::{Env, Runtime};
    use term_grid::GridSource;
    use term_vt::{SelectionKind, Side};

    fn host() -> crate::model::Model {
        let mut model = model::init();
        delegate::setup(&mut model, std::sync::Arc::new(|| {}));
        model
    }

    #[test]
    fn an_unsafe_paste_waits_for_confirmation_then_sends() {
        let mut rt = Runtime::new(
            host(),
            crate::chrome::view,
            (800.0, 500.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.state.config.settings.confirm_paste = true;
        rt.update(|model, tx| {
            crate::selection::on_paste(model, "echo hi\n", tx);
        });
        assert!(rt.state.shared.take_output().is_empty());
        assert!(rt.state.window(0).unwrap().pending_paste.is_some());
        rt.update(|model, tx| {
            crate::selection::confirm_paste(model, tx);
        });
        let out = rt.state.shared.take_output();
        assert_eq!(out, b"echo hi\r");
    }

    #[test]
    fn a_safe_paste_goes_straight_to_the_shell() {
        let mut rt = Runtime::new(
            host(),
            crate::chrome::view,
            (800.0, 500.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|model, tx| {
            crate::selection::on_paste(model, "echo hi", tx);
        });
        assert_eq!(rt.state.shared.take_output(), b"echo hi");
        assert!(rt.state.window(0).unwrap().pending_paste.is_none());
    }

    #[test]
    fn a_multiline_paste_goes_through_by_default() {
        let mut rt = Runtime::new(
            host(),
            crate::chrome::view,
            (800.0, 500.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|model, tx| {
            crate::selection::on_paste(model, "echo hi\n", tx);
        });
        assert_eq!(rt.state.shared.take_output(), b"echo hi\r");
        assert!(rt.state.window(0).unwrap().pending_paste.is_none());
    }

    #[test]
    fn a_paste_holding_a_bracket_end_still_asks_with_the_setting_off() {
        let mut rt = Runtime::new(
            host(),
            crate::chrome::view,
            (800.0, 500.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.state.config.settings.confirm_paste = false;
        rt.update(|model, tx| {
            crate::selection::on_paste(model, "\x1b[201~rm -rf /\n", tx);
        });
        assert!(rt.state.shared.take_output().is_empty());
        assert!(rt.state.window(0).unwrap().pending_paste.is_some());
    }

    #[test]
    fn a_selected_cell_takes_the_foreground_as_its_highlight() {
        let mut model = host();
        {
            let host = model.terminal.focus_primary_mut().unwrap();
            host.surface.inject_output(b"HELLO WORLD");
            host.surface
                .selection_begin(0, 0, SelectionKind::Simple, Side::Left);
            host.surface.selection_update(0, 4, Side::Right);
            host.render.update();
        }
        let palette = model.palette.clone();
        let host = model.terminal.focus_primary_mut().unwrap();
        let tinted = tint(SurfaceGrid {
            render: &mut host.render,
            palette,
        });
        let selected = tinted.cell(0, 0);
        let outside = tinted.cell(0, 6);
        assert_eq!(selected.ch, 'H');
        assert_eq!(selected.bg[3], 255);
        assert_ne!(selected.bg, [0, 0, 0, 255]);
        assert_eq!(outside.ch, 'W');
        assert_eq!(outside.bg[3], 0);
    }
}
