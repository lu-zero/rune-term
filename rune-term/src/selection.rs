//! Local selection.

#[allow(unused_imports)]
pub use rune_term_core::selection::{kind, tint, Tint};

use base64::Engine as _;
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
    let surface = host.surface.id();
    // A paste that could run as Enter asks first unless the setting says
    // not to; one carrying a bracketed-paste end always does.
    let safe =
        host.surface.paste_is_safe(text) || (!confirm && !term_vt::paste::holds_bracket_end(text));
    if safe {
        deliver_text(model, surface, text);
        tx.live_only();
    } else {
        let window = crate::model::window_id(tx.window_key()).unwrap_or(0);
        if let Some(w) = model.window_mut(window) {
            w.pending_paste = Some((mark, text.to_owned()));
        }
    }
}

/// A paste carries the clipboard's text, and its image to a program in
/// paste-events mode, which reads the data back itself; an image alone
/// pastes nothing to any other program.
pub fn on_paste_content(model: &mut Model, content: &ClipboardContent, tx: &mut Tx) {
    let image = model.terminal.focus_primary().and_then(|host| {
        host.surface
            .paste_events()
            .then(|| (host.surface.id(), content.image().map(|image| image.png())))
    });
    if let Some((surface, Some(png))) = image {
        let mut data = Vec::new();
        if !content.text().is_empty() {
            data.push(("text/plain".to_owned(), content.text().as_bytes().to_vec()));
        }
        data.push(("image/png".to_owned(), png.to_vec()));
        announce_paste(model, surface, data);
        tx.live_only();
        return;
    }
    on_paste(model, content.text(), tx);
}

/// A paste event's single-use grant: the password the listing announced, and
/// the data a program may read with it, by MIME type.
pub(crate) struct PasteGrant {
    password: String,
    data: Vec<(String, Vec<u8>)>,
    /// When the listing went out; the read follows the paste closely.
    at: std::time::Instant,
}

/// How long a paste grant is good for: the read follows the paste closely.
const GRANT_TTL: std::time::Duration = std::time::Duration::from_secs(5);

/// The raw bytes one OSC 5522 DATA packet carries, as in kitty.
const DATA_CHUNK: usize = 4096;

/// Deliver pasted text to a surface: a program in paste-events mode gets the
/// kitty listing and reads the data back itself; any other gets the paste.
fn deliver_text(model: &mut Model, surface: term_vt::SurfaceId, text: &str) {
    let events = model
        .terminal
        .get(surface)
        .is_some_and(|host| host.surface.paste_events());
    if events {
        announce_paste(
            model,
            surface,
            vec![("text/plain".to_owned(), text.as_bytes().to_vec())],
        );
    } else if let Some(host) = model.terminal.get_mut(surface) {
        host.surface.paste(text);
    }
}

/// Announce a paste in the kitty clipboard protocol: the MIME types the data
/// holds, under a single-use password the program reads them back with.
fn announce_paste(model: &mut Model, surface: term_vt::SurfaceId, data: Vec<(String, Vec<u8>)>) {
    let password = next_password();
    let notice = paste_notice(&data, &password);
    model.paste_grant.insert(
        surface,
        PasteGrant {
            password,
            data,
            at: std::time::Instant::now(),
        },
    );
    if let Some(host) = model.terminal.get_mut(surface) {
        host.surface.write(notice);
    }
}

/// The paste-event listing: OK, the MIME list under the `.` type, DONE, each
/// carrying the password, wrapped as whole OSC packets.
fn paste_notice(data: &[(String, Vec<u8>)], password: &str) -> Vec<u8> {
    let mimes = data
        .iter()
        .map(|(mime, _)| mime.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let list = base64::engine::general_purpose::STANDARD.encode(format!("{mimes}\n"));
    let mut out = format!("\x1b]5522;type=read:status=OK:pw={password}\x1b\\");
    out.push_str(&format!(
        "\x1b]5522;type=read:status=DATA:mime=Lg==:pw={password};{list}\x1b\\"
    ));
    out.push_str(&format!("\x1b]5522;type=read:status=DONE:pw={password}\x1b\\"));
    out.into_bytes()
}

/// A single-use paste password: 16 random bytes as hex, announced base64'd so
/// the field value is what the program echoes back.
fn next_password() -> String {
    use ring::rand::SecureRandom;
    let mut bytes = [0u8; 16];
    ring::rand::SystemRandom::new()
        .fill(&mut bytes)
        .expect("the system random source");
    let hex = bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    base64::engine::general_purpose::STANDARD.encode(hex)
}

/// A program's kitty clipboard read: answer the granted data it names, once.
/// A wrong password or an expired grant is refused without an answer.
pub(crate) fn on_clipboard_read(
    model: &mut Model,
    surface: term_vt::SurfaceId,
    read: term_vt::ClipboardRead,
) {
    let expired = model
        .paste_grant
        .get(&surface)
        .is_some_and(|grant| grant.at.elapsed() > GRANT_TTL);
    if expired {
        model.paste_grant.remove(&surface);
        return;
    }
    let Some(grant) = model.paste_grant.get(&surface) else {
        return;
    };
    if read.password.as_deref() != Some(grant.password.as_str()) {
        return;
    }
    let Some(grant) = model.paste_grant.remove(&surface) else {
        return;
    };
    let wanted = String::from_utf8_lossy(
        &base64::engine::general_purpose::STANDARD
            .decode(read.mime.trim())
            .unwrap_or_default(),
    )
    .into_owned();
    let mut out = String::from("\x1b]5522;type=read:status=OK\x1b\\");
    if wanted.split_whitespace().any(|want| want == ".") {
        let mimes = grant
            .data
            .iter()
            .map(|(mime, _)| mime.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let list = base64::engine::general_purpose::STANDARD.encode(format!("{mimes}\n"));
        out.push_str(&format!("\x1b]5522;type=read:status=DATA:mime=Lg==;{list}\x1b\\"));
    }
    for (mime, data) in &grant.data {
        if !wanted.split_whitespace().any(|want| want == mime) {
            continue;
        }
        for chunk in data.chunks(DATA_CHUNK) {
            out.push_str(&format!(
                "\x1b]5522;type=read:status=DATA:mime={};{}\x1b\\",
                base64::engine::general_purpose::STANDARD.encode(mime),
                base64::engine::general_purpose::STANDARD.encode(chunk),
            ));
        }
    }
    out.push_str("\x1b]5522;type=read:status=DONE\x1b\\");
    if let Some(host) = model.terminal.get_mut(surface) {
        // Bounded writes: a large answer must not become one huge message on
        // a multiplexer's control channel.
        for slice in out.into_bytes().chunks(64 * 1024) {
            host.surface.write(slice.to_vec());
        }
    }
}

/// Send the paste the user confirmed, to the pane that received it.
pub fn confirm_paste(model: &mut Model, tx: &mut Tx) {
    let window = crate::model::window_id(tx.window_key()).unwrap_or(0);
    if let Some((mark, text)) = model.window_mut(window).and_then(|w| w.pending_paste.take()) {
        if let Some(host) = model.terminal.by_mark_mut(mark) {
            let surface = host.surface.id();
            deliver_text(model, surface, &text);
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

    /// A model whose shown shell asked for paste events, with the password
    /// and the listing its first paste produced.
    fn paste_event_model(
        text: &str,
    ) -> (crate::model::Model, term_vt::SurfaceId, String, String) {
        let mut model = host();
        let surface = model
            .terminal
            .focus_primary()
            .expect("shown shell")
            .surface
            .id();
        model
            .terminal
            .get_mut(surface)
            .expect("the shell")
            .surface
            .inject_output(b"\x1b[?5522h");
        crate::selection::on_paste(&mut model, text, &mut Tx::default());
        let notice = String::from_utf8(model.shared.take_output()).expect("the listing is ASCII");
        let password = notice
            .split("status=OK:pw=")
            .nth(1)
            .and_then(|rest| rest.split('\x1b').next())
            .expect("the listing carries a password")
            .to_owned();
        (model, surface, password, notice)
    }

    fn read(mime: &str, password: &str) -> term_vt::ClipboardRead {
        use base64::Engine as _;
        term_vt::ClipboardRead {
            mime: base64::engine::general_purpose::STANDARD.encode(mime),
            password: Some(password.to_owned()),
            name: None,
            primary: false,
        }
    }

    #[test]
    fn a_paste_event_lists_its_types_and_answers_the_read() {
        use base64::Engine as _;
        let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
        let (mut model, surface, password, notice) = paste_event_model("hello");
        assert!(
            notice.contains("type=read:status=DATA:mime=Lg==:pw="),
            "{notice:?}"
        );
        assert!(
            notice.contains(&encode(b"text/plain\n")),
            "{notice:?}"
        );
        crate::selection::on_clipboard_read(&mut model, surface, read("text/plain", &password));
        let answer = String::from_utf8(model.shared.take_output()).expect("the answer is ASCII");
        assert!(answer.contains("type=read:status=OK"), "{answer:?}");
        assert!(answer.contains(&encode(b"hello")), "{answer:?}");
        assert!(answer.contains("type=read:status=DONE"), "{answer:?}");
        // The grant is single-use: a second read gets no answer.
        crate::selection::on_clipboard_read(&mut model, surface, read("text/plain", &password));
        assert!(model.shared.take_output().is_empty());
    }

    #[test]
    fn a_read_with_a_wrong_password_is_refused() {
        let (mut model, surface, password, _) = paste_event_model("hello");
        crate::selection::on_clipboard_read(&mut model, surface, read("text/plain", "wrong"));
        assert!(
            model.shared.take_output().is_empty(),
            "a wrong password gets no answer"
        );
        // The grant survives the refusal: the right password still answers.
        crate::selection::on_clipboard_read(&mut model, surface, read("text/plain", &password));
        assert!(!model.shared.take_output().is_empty());
    }

    #[test]
    fn an_expired_grant_is_refused_and_dropped() {
        let (mut model, surface, password, _) = paste_event_model("hello");
        model.paste_grant.get_mut(&surface).expect("the grant").at =
            std::time::Instant::now() - std::time::Duration::from_secs(10);
        crate::selection::on_clipboard_read(&mut model, surface, read("text/plain", &password));
        assert!(model.shared.take_output().is_empty());
        assert!(model.paste_grant.is_empty(), "the expired grant is dropped");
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
