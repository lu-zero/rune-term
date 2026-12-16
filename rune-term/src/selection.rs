//! Local selection.

#[allow(unused_imports)]
pub use rune_term_core::selection::{kind, tint, Tint};

use base64::Engine;
use rune::{ClipboardContent, Tx};

use crate::chrome::Notice;
use crate::model::Model;

/// iTerm2 limits one OSC sequence to 1 MiB; keep the base64 chunks below it.
const IMAGE_PART: usize = 512 * 1024;
/// Larger PNGs are not worth pushing through a PTY as base64 keystrokes.
const IMAGE_LIMIT: usize = 768 * 1024;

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

/// A paste can carry an image as well as text. Images go to the program on
/// stdin as iTerm2's multipart inline-file sequence, which terminal apps that
/// accept image attachments read from their input.
pub fn on_paste_content(model: &mut Model, content: &ClipboardContent, tx: &mut Tx) {
    if let Some(image) = content.image() {
        let png = image.png();
        if png.len() > IMAGE_LIMIT {
            let window = crate::model::window_id(tx.window_key()).unwrap_or(0);
            if let Some(w) = model.window_mut(window) {
                w.notices.push(Notice {
                    title: "Image too large to paste".to_owned(),
                    detail: format!(
                        "{} KiB; the limit is {} KiB",
                        png.len() / 1024,
                        IMAGE_LIMIT / 1024
                    ),
                    source: None,
                    group: None,
                    retry: None,
                });
            }
            tx.live_only();
            return;
        }
        if let Some(host) = model.terminal.focus_primary() {
            send_image(model, host.surface.id(), png);
            tx.live_only();
        }
        return;
    }
    on_paste(model, content.text(), tx);
}

/// Send a pasted image to one pane. A program that asked for bracketed
/// paste reads it as a paste, which is where a TUI looks for an image;
/// otherwise the sequence goes as typed keys.
pub(crate) fn send_image(model: &Model, surface: term_vt::SurfaceId, png: &[u8]) {
    let Some(host) = model.terminal.get(surface) else {
        return;
    };
    let bracketed = host.surface.bracketed_paste();
    host.surface.write(image_input(png, bracketed));
}

/// The image sequence as the program reads it: iTerm2's multipart OSC 1337,
/// between bracketed-paste markers when `bracketed`.
fn image_input(png: &[u8], bracketed: bool) -> Vec<u8> {
    let bytes = image_paste_bytes(png);
    if !bracketed {
        return bytes;
    }
    let mut framed = Vec::with_capacity(
        bytes.len() + term_vt::paste::BRACKETED_START.len() + term_vt::paste::BRACKETED_END.len(),
    );
    framed.extend_from_slice(term_vt::paste::BRACKETED_START);
    framed.extend_from_slice(&bytes);
    framed.extend_from_slice(term_vt::paste::BRACKETED_END);
    framed
}

/// `OSC 1337;File` in iTerm2's multipart form, so tmux's small OSC limit is
/// never reached and a program can read the PNG from its input.
fn image_paste_bytes(png: &[u8]) -> Vec<u8> {
    let encoded = base64::engine::general_purpose::STANDARD.encode(png);
    let mut out = Vec::with_capacity(encoded.len() + 64);
    out.extend_from_slice(b"\x1b]1337;MultipartFile=inline=1\x07");
    for part in encoded.as_bytes().chunks(IMAGE_PART) {
        out.extend_from_slice(b"\x1b]1337;FilePart=");
        out.extend_from_slice(part);
        out.push(b'\x07');
    }
    out.extend_from_slice(b"\x1b]1337;FileEnd\x07");
    out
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
    fn a_pasted_image_follows_the_panes_bracketed_paste() {
        let mut model = host();
        let surface = model
            .terminal
            .focus_primary()
            .expect("shown shell")
            .surface
            .id();
        send_image(&model, surface, b"\x89PNG\r\n\x1a\nIHDR0000");
        let bare = model.shared.take_output();
        assert!(
            bare.starts_with(b"\x1b]1337;MultipartFile=inline=1\x07"),
            "{bare:?}"
        );
        model
            .terminal
            .get_mut(surface)
            .expect("the shell")
            .surface
            .inject_output(b"\x1b[?2004h");
        send_image(&model, surface, b"\x89PNG\r\n\x1a\nIHDR0000");
        let framed = model.shared.take_output();
        assert!(framed.starts_with(b"\x1b[200~"), "{framed:?}");
        assert!(framed.ends_with(b"\x1b[201~"), "{framed:?}");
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

#[cfg(test)]
mod image_paste_tests {
    use super::*;

    #[test]
    fn an_image_becomes_a_multipart_iterm_file() {
        let png = b"\x89PNG\r\n\x1a\nIHDR0000";
        let bytes = image_paste_bytes(png);
        let text = String::from_utf8(bytes).expect("OSC bytes are ASCII");
        assert!(text.starts_with("\x1b]1337;MultipartFile=inline=1\x07"));
        assert_eq!(text.matches("\x1b]1337;FilePart=").count(), 1);
        assert!(text.ends_with("\x1b]1337;FileEnd\x07"));
        assert!(text.contains(&base64::engine::general_purpose::STANDARD.encode(png)));
    }

    #[test]
    fn an_image_is_one_paste_when_the_program_asked_for_bracketed_paste() {
        let png = b"\x89PNG\r\n\x1a\nIHDR0000";
        let bare = image_input(png, false);
        let framed = image_input(png, true);
        assert!(framed.starts_with(term_vt::paste::BRACKETED_START));
        assert!(framed.ends_with(term_vt::paste::BRACKETED_END));
        let inner = &framed
            [term_vt::paste::BRACKETED_START.len()..framed.len() - term_vt::paste::BRACKETED_END.len()];
        assert_eq!(inner, &bare[..]);
    }
}
