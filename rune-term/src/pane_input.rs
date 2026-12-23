//! The focused pane maps physical keys, the wheel, and the pointer onto the shell.
//! App chords return false, except copy, paste, search, and tabs, which this shell handles.
//! Terminal delivery primitives live in `rune_term_core::terminal_input`.

use std::time::Duration;

use rune::{Drag, Key, KeyEvent, PhysicalInput, PointerEvent, Tx, WheelEvent};
use rune_term_core::hyperlink::{self, OpenDecision};
use rune_term_core::input as core_input;
use rune_term_core::terminal_input as core_terminal;

use crate::model::Model;
#[cfg(all(test, not(feature = "pty")))]
use crate::surfaces::Pointer;
use crate::surfaces::{HostSurface, SHOWN_PANE};

#[cfg(all(test, not(feature = "pty")))]
pub fn on_physical(model: &mut Model, event: &PhysicalInput, tx: &mut Tx) -> bool {
    on_physical_mark(model, crate::chrome::PANE_MARK, event, tx)
}

pub fn on_physical_mark(model: &mut Model, mark: u32, event: &PhysicalInput, tx: &mut Tx) -> bool {
    match event {
        PhysicalInput::Key {
            key,
            mods,
            pressed,
            repeat,
            text,
            consumed_mods,
        } => deliver(
            model,
            mark,
            core_input::code(*key),
            core_input::mods_of(*mods),
            *pressed,
            *repeat,
            text.as_deref(),
            core_input::mods_of(*consumed_mods),
            tx,
        ),
        PhysicalInput::FocusLost => {
            if let Some(host) = host_mut(model, mark) {
                core_terminal::focus_lost(host);
            }
            false
        }
        PhysicalInput::Modifiers(_) => false,
    }
}

/// Wheel points become fractional lines of the drawn row. A zero-line event
/// still returns true, so an ancestor scroll does not also move.
pub fn on_wheel_mark(
    model: &mut Model,
    mark: u32,
    event: WheelEvent,
    scale: f32,
    tx: &mut Tx,
) -> bool {
    let Some(host) = host_mut(model, mark) else {
        return false;
    };
    let (lines, program_consumed) = core_terminal::wheel(
        host,
        event.x,
        event.y,
        event.dx,
        event.dy,
        event.mods.shift,
        scale,
        core_input::modifiers(event.mods),
    );
    if lines != 0 && !program_consumed {
        crate::scrollback::note_activity(host, tx);
    }
    tx.live_only();
    true
}

pub fn on_drag_mark(model: &mut Model, mark: u32, drag: &mut Drag, scale: f32, tx: &mut Tx) {
    let Some(button) = core_input::button_code(tx.button()) else {
        return;
    };
    let Some(host) = host_mut(model, mark) else {
        return;
    };
    let action = core_terminal::gesture(
        host,
        core_input::phase(drag.phase),
        drag.x,
        drag.y,
        drag.clicks,
        button,
        core_input::modifiers(tx.mods()),
        scale,
        true,
    );
    apply_link_action(model, action, tx);
}

fn link_action(uri: &str) -> core_terminal::LinkAction {
    match hyperlink::open_decision(uri) {
        OpenDecision::Open => core_terminal::LinkAction::Open(uri.to_owned()),
        OpenDecision::Confirm => core_terminal::LinkAction::Confirm(uri.to_owned()),
        OpenDecision::Refuse => core_terminal::LinkAction::Refused,
    }
}

fn apply_link_action(model: &mut Model, action: core_terminal::LinkAction, tx: &mut Tx) {
    match action {
        core_terminal::LinkAction::Open(uri) => {
            if let Err(err) = tx.open_url(&uri) {
                eprintln!("not opening link {uri}: {err}");
            }
            tx.wake_after(Duration::ZERO);
        }
        core_terminal::LinkAction::Refused => {
            tx.wake_after(Duration::ZERO);
        }
        core_terminal::LinkAction::Confirm(uri) => {
            let window = crate::model::window_id(tx.window_key()).unwrap_or(0);
            if let Some(w) = model.window_mut(window) {
                w.pending_link_open = Some(uri);
            }
            tx.wake_after(Duration::ZERO);
        }
        core_terminal::LinkAction::None => {
            tx.live_only();
        }
    }
}

/// Bare motion is button 3. A drag already reported the held button.
pub fn on_pointer_move_mark(
    model: &mut Model,
    mark: u32,
    point: PointerEvent,
    scale: f32,
    tx: &mut Tx,
) {
    let Some(host) = host_mut(model, mark) else {
        return;
    };
    let outcome = core_terminal::pointer_move(
        host,
        point.x,
        point.y,
        scale,
        core_input::modifiers(tx.mods()),
    );
    if outcome.changed_hover {
        tx.wake_after(Duration::ZERO);
    }
}

pub fn on_secondary_mark(
    model: &mut Model,
    mark: u32,
    point: PointerEvent,
    scale: f32,
    tx: &mut Tx,
) {
    crate::chrome_view::focus_mark(model, 0, mark, tx);
    let report = model.config.settings.report_right_click;
    let Some(host) = host_mut(model, mark) else {
        return;
    };
    let mods = core_input::modifiers(tx.mods());
    if core_terminal::secondary_press(host, point.x, point.y, scale, mods, report) {
        tx.live_only();
        return;
    }

    let link = core_input::cell_under(host, point.x, point.y, scale)
        .and_then(|(col, row)| hyperlink::resolve(host, usize::from(row), usize::from(col)));
    let has_selection = host.surface.selection_text().is_some_and(|t| !t.is_empty());
    let window = crate::model::window_id(tx.window_key()).unwrap_or(0);
    if let Some(w) = model.window_mut(window) {
        w.menu_link = link;
    }
    let mut menu = rune::PopupMenu::new();
    if model.window(window).is_some_and(|w| w.menu_link.is_some()) {
        menu = menu
            .item(rune::PopupItem::new("open-link", "Open Link"))
            .item(rune::PopupItem::new("copy-link", "Copy Link"))
            .separator();
    }
    if has_selection {
        menu = menu.item(rune::PopupItem::new("copy", "Copy"));
    }
    menu = menu
        .item(rune::PopupItem::new("paste", "Paste"))
        .separator()
        .item(rune::PopupItem::new("search", "Search"))
        .item(rune::PopupItem::new("new-tab", "New Tab"))
        .item(rune::PopupItem::new("edit-profile", "Edit Profile…"))
        .separator()
        .item(rune::PopupItem::new("split-right", "Split Right").key_equivalent(shortcut("cmd+d")))
        .item(
            rune::PopupItem::new("split-down", "Split Down")
                .key_equivalent(shortcut("cmd+shift+d")),
        );
    if crate::tabs::has_panes(model, 0) || crate::mux::kills(model, 0, model.active(0)) {
        menu = menu.item(
            rune::PopupItem::new("close-pane", "Close Pane").key_equivalent(shortcut("cmd+w")),
        );
    }
    menu = menu.item(rune::PopupItem::new("reset-pane", "Reset Pane"));
    menu = crate::mux::menu(model, menu);
    tx.popup_menu(
        menu,
        point.window(),
        move |model: &mut Model, picked, tx| {
            if let Some(id) = picked {
                context_action(model, mark, id, tx);
            }
        },
    );
}

fn shortcut(text: &str) -> rune::Shortcut {
    text.parse().expect("a shortcut")
}

fn context_action(model: &mut Model, mark: u32, id: &str, tx: &mut Tx) {
    let window = crate::model::window_id(tx.window_key()).unwrap_or(0);
    match id {
        "copy-link" => {
            if let Some(link) = model.window_mut(window).and_then(|w| w.menu_link.take()) {
                tx.copy(link.uri);
            }
        }
        "open-link" => {
            if let Some(link) = model.window_mut(window).and_then(|w| w.menu_link.take()) {
                apply_link_action(model, link_action(&link.uri), tx);
            }
        }
        "copy" => {
            let Some(text) = host_mut(model, mark)
                .and_then(|host| host.surface.selection_text())
                .filter(|text| !text.is_empty())
            else {
                return;
            };
            tx.copy(text);
        }
        "paste" => tx.request_paste(),
        "edit-profile" => {
            let name = model
                .active_tab(window)
                .map(|tab| tab.profile.clone())
                .unwrap_or_else(|| model.config.default_profile_name().to_owned());
            crate::settings_ui::open_profile(model, &name);
            tx.live_only();
        }
        "search" => crate::search::toggle(model, window, tx),
        "new-tab" => {
            if !crate::mux::open_window(model, window) {
                crate::tabs::open(model, window);
            }
            crate::tabs::reveal(model, window, tx);
        }
        "split-right" => crate::tabs::split(model, window, crate::split::Axis::Horizontal, tx),
        "split-down" => crate::tabs::split(model, window, crate::split::Axis::Vertical, tx),
        "close-pane" => crate::tabs::close_pane(model, window, tx),
        "reset-pane" => {
            // Resolve the surface the way the input path resolves marks: the
            // single-pane view wires the SHOWN_PANE sentinel, not a leaf mark.
            let surface = host_mut(model, mark).map(|host| host.surface.id());
            if let Some(surface) = surface {
                crate::reset::pane(model, surface);
            }
        }
        _ if crate::mux::menu_action(model, window, id) => {}
        _ if id.starts_with("show-window:") => {
            if let Some(at) = crate::mux::show(model, &id["show-window:".len()..]) {
                crate::tabs::reveal(model, at, tx);
            }
        }
        _ => {}
    }
}

/// Keys that arrive before a click focuses the pane. The window still fills
/// `Tx::physical_key` and `Tx::key_base`. Once the pane is focused,
/// `on_physical` is the only path, so this does not write the key twice.
pub fn on_key(model: &mut Model, event: &KeyEvent, tx: &mut Tx) -> bool {
    let window = crate::model::window_id(tx.window_key()).unwrap_or(0);
    if crate::search::is_chord(&event.key, event.mods) {
        crate::search::open(model, window, tx);
        return true;
    }
    if tx.focused().is_some() {
        return false;
    }
    let text = match &event.key {
        Key::Text(text) => Some(text.clone()),
        Key::Command(c) => Some(c.to_string()),
        _ => None,
    };
    let code = tx
        .physical_key()
        .map(core_input::code)
        .unwrap_or_else(|| core_input::logical_code(&event.key));
    let mark = model
        .terminal
        .focus_primary()
        .map(|host| host.mark)
        .unwrap_or(crate::chrome::PANE_MARK);
    deliver(
        model,
        mark,
        code,
        core_input::mods_of(event.mods),
        true,
        tx.key_repeat(),
        text.as_deref(),
        core_input::mods_of(core_input::consumed_logical(
            event.mods,
            text.as_deref(),
            tx.key_base(),
        )),
        tx,
    )
}

/// The host a pane event belongs to. Mark 0 is the shell the window shows.
fn host_mut(model: &mut Model, mark: u32) -> Option<&mut HostSurface> {
    let window = model.terminal.focus_window();
    if model.terminal.host_for_pane_mut(window, mark, SHOWN_PANE).is_some() {
        model.terminal.host_for_pane_mut(window, mark, SHOWN_PANE)
    } else {
        model.terminal.focus_primary_mut()
    }
}

#[allow(clippy::too_many_arguments)]
fn deliver(
    model: &mut Model,
    mark: u32,
    code: term_input::PhysicalKeyCode,
    mods: term_input::Mods,
    pressed: bool,
    repeat: bool,
    text: Option<&str>,
    consumed: term_input::Mods,
    tx: &mut Tx,
) -> bool {
    if term_input::is_app_chord(code, mods) {
        return handle_app_chord(model, code, mods, pressed, tx);
    }
    if let Some(sign) = term_input::scroll_chord(code, mods) {
        if pressed {
            if let Some(host) = host_mut(model, mark) {
                core_terminal::scroll_by_lines(host, sign.saturating_mul(i32::from(host.rows)));
            }
            tx.live_only();
        }
        return true;
    }
    let mapped = term_input::map_key(code, mods, pressed, repeat, text, consumed);
    // First input on the pane answers a bell that rang while we were
    // already on its tab.
    let rang = host_mut(model, mark).is_some_and(|host| std::mem::replace(&mut host.bell, false));
    let window = model.terminal.focus_window();
    let Some(surface) = model
        .terminal
        .host_for_pane(window, mark, SHOWN_PANE)
        .or_else(|| model.terminal.focus_primary())
        .map(|host| host.surface.id())
    else {
        return false;
    };
    // A mux is the pane's terminal and has the terminfo Home/End, arrows and
    // F-keys belong to, so it encodes a named key for the pane's own TERM
    // instead of taking ours literally. Kitty sequences are already
    // unambiguous and stay bytes.
    if mapped.action != term_input::KeyAction::Release
        && !mapped.composing
        && model.shared.is_mux(surface)
        && model
            .terminal
            .get(surface)
            .is_some_and(|host| host.surface.kitty_flags().is_empty())
    {
        if let Some(name) = mux_key_name(mapped.key, mapped.mods) {
            if model.shared.send_mux_key(surface, &name) {
                return true;
            }
        }
    }
    // A remote TUI cannot read the user's clipboard itself. When a program is
    // in front, inject a clipboard image; every other Ctrl+V stays a key so
    // the program's own text/image paste handling still runs.
    if pressed
        && code == term_input::PhysicalKeyCode::KeyV
        && mods.ctrl
        && !mods.alt
        && !mods.cmd
        && !mods.logo
        && !mods.shift
        && model.shared.is_mux(surface)
    {
        let fallback = mapped.clone();
        tx.read_clipboard(move |model: &mut Model, content, tx| {
            if let Some(image) = content.image() {
                crate::selection::send_image(model, surface, image.png());
                tx.live_only();
                return;
            }
            if let Some(host) = model.terminal.get_mut(surface) {
                if core_terminal::deliver_mapped_key(host, &fallback) {
                    tx.wake_after(Duration::ZERO);
                }
            }
        });
        return true;
    }
    let Some(host) = host_mut(model, mark) else {
        return false;
    };
    let wrote = core_terminal::deliver_mapped_key(host, &mapped);
    if wrote {
        tx.wake_after(Duration::ZERO);
    }
    wrote || rang
}

/// The multiplexer's name for a key whose legacy bytes come from terminfo,
/// so the mux encodes it for the pane's terminal rather than the client's.
fn mux_key_name(key: Option<term_input::Key>, mods: term_input::Modifiers) -> Option<String> {
    use term_input::{Key, Modifiers};
    if mods.contains(Modifiers::SUPER) {
        return None;
    }
    let name = match key? {
        Key::Up => "Up".to_owned(),
        Key::Down => "Down".to_owned(),
        Key::Left => "Left".to_owned(),
        Key::Right => "Right".to_owned(),
        Key::Home => "Home".to_owned(),
        Key::End => "End".to_owned(),
        Key::PageUp => "PPage".to_owned(),
        Key::PageDown => "NPage".to_owned(),
        Key::Insert => "IC".to_owned(),
        Key::Delete => "DC".to_owned(),
        Key::F(n) if (1..=12).contains(&n) => format!("F{n}"),
        _ => return None,
    };
    let mut out = String::new();
    for (bit, prefix) in [
        (Modifiers::CTRL, "C-"),
        (Modifiers::ALT, "M-"),
        (Modifiers::SHIFT, "S-"),
    ] {
        if mods.contains(bit) {
            out.push_str(prefix);
        }
    }
    out.push_str(&name);
    Some(out)
}

fn handle_app_chord(
    model: &mut Model,
    code: term_input::PhysicalKeyCode,
    mods: term_input::Mods,
    pressed: bool,
    tx: &mut Tx,
) -> bool {
    // A Ctrl+Tab release is not a tab character. Other chord releases are ignored.
    if !pressed {
        return code == term_input::PhysicalKeyCode::Tab;
    }
    let window = crate::model::window_id(tx.window_key()).unwrap_or(0);
    if code == term_input::PhysicalKeyCode::KeyC {
        crate::selection::copy(model, tx);
        return true;
    }
    if code == term_input::PhysicalKeyCode::KeyF {
        crate::search::open(model, window, tx);
        return true;
    }
    if code == term_input::PhysicalKeyCode::Comma {
        crate::settings_ui::open(model);
        return true;
    }
    if code == term_input::PhysicalKeyCode::KeyV {
        tx.request_paste();
        return true;
    }
    if code == term_input::PhysicalKeyCode::KeyT {
        if !crate::mux::open_window(model, window) {
            crate::tabs::open(model, window);
        }
        crate::tabs::reveal(model, window, tx);
        return true;
    }
    if code == term_input::PhysicalKeyCode::KeyW {
        crate::tabs::close_pane(model, window, tx);
        crate::tabs::reveal(model, window, tx);
        return true;
    }
    if code == term_input::PhysicalKeyCode::KeyD {
        let axis = if mods.shift {
            crate::split::Axis::Vertical
        } else {
            crate::split::Axis::Horizontal
        };
        crate::tabs::split(model, window, axis, tx);
        return true;
    }
    if let Some(digit) = core_input::tab_digit(code) {
        crate::tabs::select_digit(model, window, digit);
        crate::tabs::reveal(model, window, tx);
        return true;
    }
    if code == term_input::PhysicalKeyCode::Tab {
        let delta = if mods.shift { -1 } else { 1 };
        crate::tabs::cycle(model, window, delta);
        crate::tabs::reveal(model, window, tx);
        return true;
    }
    false
}

#[cfg(all(test, not(feature = "pty")))]
mod tests {
    use super::*;
    use crate::delegate;
    use crate::model;
    use rune::{Env, Phase, PhysicalKeyCode as Code, Runtime, Shell};

    fn host() -> Model {
        let mut model = model::init();
        delegate::setup(&mut model, std::sync::Arc::new(|| {}));
        model
    }

    fn press(
        model: &mut Model,
        key: Code,
        mods: rune::Mods,
        text: Option<&str>,
        consumed: rune::Mods,
    ) -> bool {
        let event = PhysicalInput::Key {
            key,
            mods,
            pressed: true,
            repeat: false,
            text: text.map(str::to_owned),
            consumed_mods: consumed,
        };
        on_physical(model, &event, &mut Tx::default())
    }

    /// A bell that rang while we were already on the tab is answered by
    /// the first keypress into the pane.
    #[test]
    fn first_input_on_the_focused_pane_clears_its_bell() {
        let mut model = host();
        let surface = model.terminal.focus_primary().unwrap().surface.id();
        model.terminal.get_mut(surface).unwrap().bell = true;
        assert!(press(
            &mut model,
            Code::KeyA,
            rune::Mods::default(),
            Some("a"),
            rune::Mods::default()
        ));
        assert!(!model.terminal.get(surface).unwrap().bell);
    }

    #[test]
    fn a_letter_reaches_the_shell() {
        let mut model = host();
        assert!(press(
            &mut model,
            Code::KeyA,
            rune::Mods::default(),
            Some("a"),
            rune::Mods::default()
        ));
        assert_eq!(model.shared.take_output(), b"a");
    }

    fn route_to_mux(model: &mut Model) -> std::sync::mpsc::Receiver<Vec<u8>> {
        let surface = model.terminal.focus_primary().unwrap().surface.id();
        let (tx, rx) = std::sync::mpsc::channel();
        model.shared.route_to_mux(surface, tx, 7);
        rx
    }

    #[test]
    fn a_mux_pane_gets_named_keys_and_text_stays_bytes() {
        let mut model = host();
        let rx = route_to_mux(&mut model);
        assert!(press(
            &mut model,
            Code::Home,
            rune::Mods::default(),
            None,
            rune::Mods::default()
        ));
        assert_eq!(rx.try_recv().unwrap(), b"send-keys -t %7 Home\n");
        assert!(press(
            &mut model,
            Code::KeyA,
            rune::Mods::default(),
            Some("a"),
            rune::Mods::default()
        ));
        assert_eq!(rx.try_recv().unwrap(), b"send-keys -t %7 -H 61\n");
    }

    #[test]
    fn a_kitty_pane_keeps_its_own_encoding() {
        let mut model = host();
        let rx = route_to_mux(&mut model);
        model
            .terminal
            .focus_primary_mut()
            .unwrap()
            .surface
            .inject_output(b"\x1b[>1u");
        assert!(press(
            &mut model,
            Code::ArrowRight,
            rune::Mods::default(),
            None,
            rune::Mods::default()
        ));
        assert_eq!(rx.try_recv().unwrap(), b"send-keys -t %7 -H 1b 5b 43\n");
    }

    #[test]
    fn mux_key_names_carry_modifiers_and_skip_super() {
        use term_input::{Key, Modifiers};
        assert_eq!(
            mux_key_name(Some(Key::F(5)), Modifiers::CTRL | Modifiers::SHIFT).as_deref(),
            Some("C-S-F5")
        );
        assert_eq!(
            mux_key_name(Some(Key::Left), Modifiers::ALT).as_deref(),
            Some("M-Left")
        );
        assert_eq!(mux_key_name(Some(Key::Char('a')), Modifiers::empty()), None);
        assert_eq!(mux_key_name(Some(Key::Home), Modifiers::SUPER), None);
    }

    #[test]
    fn consumed_alt_reaches_the_shell_as_text() {
        let mut model = host();
        let alt = rune::Mods {
            alt: true,
            ..rune::Mods::default()
        };
        assert!(press(&mut model, Code::KeyA, alt, Some("å"), alt));
        assert_eq!(model.shared.take_output(), "å".as_bytes());
    }

    #[test]
    fn alt_the_text_does_not_spend_sends_escape_first() {
        let mut model = host();
        let alt = rune::Mods {
            alt: true,
            ..rune::Mods::default()
        };
        assert!(press(
            &mut model,
            Code::KeyB,
            alt,
            Some("b"),
            rune::Mods::default()
        ));
        assert_eq!(model.shared.take_output(), b"\x1bb");
    }

    #[test]
    fn a_numpad_digit_reaches_the_shell() {
        let mut model = host();
        assert!(press(
            &mut model,
            Code::Numpad5,
            rune::Mods::default(),
            Some("5"),
            rune::Mods::default()
        ));
        assert_eq!(model.shared.take_output(), b"5");
    }

    #[test]
    fn ctrl_c_reaches_the_shell() {
        let mut model = host();
        let ctrl = rune::Mods {
            ctrl: true,
            cmd: !cfg!(target_os = "macos"),
            ..rune::Mods::default()
        };
        assert!(press(
            &mut model,
            Code::KeyC,
            ctrl,
            Some("c"),
            rune::Mods::default()
        ));
        assert_eq!(model.shared.take_output(), [0x03]);
    }

    #[test]
    fn the_settings_chord_writes_nothing_to_the_shell() {
        let mut model = host();
        assert!(press(
            &mut model,
            Code::Comma,
            copy_mods(),
            None,
            rune::Mods::default()
        ));
        assert!(model.shared.take_output().is_empty());
    }

    fn leaf_surface(model: &Model, index: usize) -> term_vt::SurfaceId {
        let crate::chrome::Node::Leaf(leaf) = &model.window(0).unwrap().tabs[index].root else {
            panic!("tab {index} is not one shell");
        };
        leaf.surface
    }

    #[test]
    fn command_t_opens_a_tab() {
        let mut model = host();
        let first = model.terminal.focus_primary().unwrap().surface.id();
        assert!(press(
            &mut model,
            Code::KeyT,
            copy_mods(),
            None,
            rune::Mods::default()
        ));
        assert!(model.shared.take_output().is_empty());
        assert_eq!(model.window(0).unwrap().tabs.len(), 2);
        assert_eq!(model.terminal.len(), 2);
        assert_eq!(model.active(0), 1);
        let second = model.terminal.focus_primary().unwrap().surface.id();
        assert_ne!(first, second);
        assert_eq!(leaf_surface(&model, 1), second);
        assert!(press(
            &mut model,
            Code::KeyA,
            rune::Mods::default(),
            Some("a"),
            rune::Mods::default()
        ));
        assert_eq!(model.shared.take_output(), b"a");
    }

    #[test]
    fn logo_and_cmd_open_a_tab_only_on_macos() {
        let mut model = host();
        let cmd = rune::Mods {
            logo: true,
            cmd: true,
            ..rune::Mods::default()
        };
        let took = press(&mut model, Code::KeyT, cmd, None, rune::Mods::default());
        assert!(model.shared.take_output().is_empty());
        if cfg!(target_os = "macos") {
            assert!(took);
            assert_eq!(model.window(0).unwrap().tabs.len(), 2);
            assert_eq!(model.active(0), 1);
        } else {
            assert!(!took);
            assert_eq!(model.window(0).unwrap().tabs.len(), 1);
        }
    }

    #[test]
    fn command_1_selects_the_first_tab_on_macos() {
        let mut model = host();
        let first = model.terminal.focus_primary().unwrap().surface.id();
        assert!(press(
            &mut model,
            Code::KeyT,
            copy_mods(),
            None,
            rune::Mods::default()
        ));
        let cmd = rune::Mods {
            logo: true,
            cmd: true,
            ..rune::Mods::default()
        };
        let took = press(&mut model, Code::Digit1, cmd, None, rune::Mods::default());
        assert!(model.shared.take_output().is_empty());
        if cfg!(target_os = "macos") {
            assert!(took);
            assert_eq!(model.active(0), 0);
            assert_eq!(model.terminal.focus_primary().unwrap().surface.id(), first);
            assert!(press(
                &mut model,
                Code::Digit9,
                cmd,
                None,
                rune::Mods::default()
            ));
            assert_eq!(model.active(0), 0);
            assert!(model.shared.take_output().is_empty());
        } else {
            assert!(!took);
            assert_eq!(model.active(0), 1);
        }
    }

    #[test]
    fn ctrl_tab_cycles_tabs() {
        let mut model = host();
        let first = model.terminal.focus_primary().unwrap().surface.id();
        assert!(press(
            &mut model,
            Code::KeyT,
            copy_mods(),
            None,
            rune::Mods::default()
        ));
        let second = model.terminal.focus_primary().unwrap().surface.id();
        let ctrl = rune::Mods {
            ctrl: true,
            ..rune::Mods::default()
        };
        assert!(press(
            &mut model,
            Code::Tab,
            ctrl,
            None,
            rune::Mods::default()
        ));
        assert_eq!(model.active(0), 0);
        assert_eq!(model.terminal.focus_primary().unwrap().surface.id(), first);
        let back = rune::Mods {
            ctrl: true,
            shift: true,
            ..rune::Mods::default()
        };
        assert!(press(
            &mut model,
            Code::Tab,
            back,
            None,
            rune::Mods::default()
        ));
        assert_eq!(model.active(0), 1);
        assert_eq!(model.terminal.focus_primary().unwrap().surface.id(), second);
        assert!(model.shared.take_output().is_empty());
    }

    fn tabs_len(model: &Model) -> usize {
        model.window(0).unwrap().tabs.len()
    }

    #[test]
    fn command_w_closes_the_selected_tab() {
        let mut model = host();
        let first = model.terminal.focus_primary().unwrap().surface.id();
        assert!(press(
            &mut model,
            Code::KeyT,
            copy_mods(),
            None,
            rune::Mods::default()
        ));
        assert!(press(
            &mut model,
            Code::KeyW,
            copy_mods(),
            None,
            rune::Mods::default()
        ));
        assert!(model.shared.take_output().is_empty());
        assert_eq!(tabs_len(&model), 1);
        assert_eq!(model.terminal.len(), 1);
        assert_eq!(model.active(0), 0);
        assert_eq!(model.terminal.focus_primary().unwrap().surface.id(), first);
    }

    #[test]
    fn command_d_splits_and_command_w_closes_a_pane_before_the_tab() {
        if !cfg!(target_os = "macos") {
            return;
        }
        let mut model = host();
        let cmd = rune::Mods {
            logo: true,
            cmd: true,
            ..rune::Mods::default()
        };
        let shift_cmd = rune::Mods { shift: true, ..cmd };
        let first = model.terminal.focus_primary().unwrap().surface.id();
        let panes =
            |model: &Model| crate::tabs::surfaces_of(&model.window(0).unwrap().tabs[0].root);
        assert!(press(
            &mut model,
            Code::KeyD,
            cmd,
            None,
            rune::Mods::default()
        ));
        let root = model.window(0).unwrap().tabs[0].root.clone();
        let crate::chrome::Node::Split { axis, .. } = root else {
            panic!("no split");
        };
        assert_eq!(axis, crate::split::Axis::Horizontal);
        let right = panes(&model)[1];
        let shown = crate::tabs::surface_of(&model.window(0).unwrap().tabs[0]);
        assert_eq!(shown, Some(right), "the new pane has focus");
        assert!(press(
            &mut model,
            Code::KeyD,
            shift_cmd,
            None,
            rune::Mods::default()
        ));
        assert_eq!(panes(&model).len(), 3);
        assert!(model.shared.take_output().is_empty(), "the shell got no D");

        assert!(press(
            &mut model,
            Code::KeyW,
            cmd,
            None,
            rune::Mods::default()
        ));
        assert!(press(
            &mut model,
            Code::KeyW,
            cmd,
            None,
            rune::Mods::default()
        ));
        assert_eq!(
            model.window(0).unwrap().tabs.len(),
            1,
            "the tab stays while it has a pane"
        );
        assert_eq!(panes(&model), [first]);
        assert_eq!(model.terminal.len(), 1);
        assert!(press(
            &mut model,
            Code::KeyW,
            cmd,
            None,
            rune::Mods::default()
        ));
        assert!(model.window(0).unwrap().tabs.is_empty());
    }

    #[test]
    fn the_last_tab_closes_the_window() {
        let mut rt = Runtime::new(
            host(),
            crate::chrome::view,
            (800.0, 500.0),
            Env::new(true, 1.0),
        );
        rt.update(|model, tx| {
            let event = PhysicalInput::Key {
                key: Code::KeyW,
                mods: copy_mods(),
                pressed: true,
                repeat: false,
                text: None,
                consumed_mods: rune::Mods::default(),
            };
            assert!(on_physical(model, &event, tx));
        });
        assert!(rt.state.window(0).unwrap().tabs.is_empty());
        assert_eq!(rt.state.terminal.len(), 0);
        assert_eq!(rt.shell_request, Some(Shell::Close));
    }

    #[test]
    fn shift_page_up_scrolls_and_writes_nothing() {
        let mut model = host();
        {
            let host = model.terminal.focus_primary_mut().unwrap();
            host.rows = 24;
            let mut bytes = Vec::new();
            for _ in 0..40 {
                bytes.extend_from_slice(b"line\r\n");
            }
            host.surface.inject_output(&bytes);
        }
        let shift = rune::Mods {
            shift: true,
            ..rune::Mods::default()
        };
        assert!(press(
            &mut model,
            Code::PageUp,
            shift,
            None,
            rune::Mods::default()
        ));
        assert!(model.shared.take_output().is_empty());
        let host = model.terminal.focus_primary_mut().unwrap();
        host.render.update();
        assert!(host.render.display_offset() > 0);
    }

    fn type_key(model: &mut Model, event: KeyEvent) -> bool {
        on_key(model, &event, &mut Tx::default())
    }

    #[test]
    fn an_unfocused_letter_reaches_the_shell() {
        let mut model = host();
        assert!(type_key(
            &mut model,
            KeyEvent {
                key: Key::Text("a".into()),
                mods: rune::Mods::default(),
            }
        ));
        assert_eq!(model.shared.take_output(), b"a");
    }

    #[test]
    fn an_unfocused_option_letter_reaches_the_shell_as_text() {
        let mut model = host();
        assert!(type_key(
            &mut model,
            KeyEvent {
                key: Key::Text("å".into()),
                mods: rune::Mods {
                    alt: true,
                    ..rune::Mods::default()
                },
            }
        ));
        assert_eq!(model.shared.take_output(), "å".as_bytes());
    }

    #[test]
    fn an_unfocused_command_t_opens_a_tab_on_macos() {
        let mut model = host();
        let took = type_key(
            &mut model,
            KeyEvent {
                key: Key::Command('t'),
                mods: rune::Mods {
                    logo: true,
                    cmd: true,
                    ..rune::Mods::default()
                },
            },
        );
        assert!(model.shared.take_output().is_empty());
        if cfg!(target_os = "macos") {
            assert!(took);
            assert_eq!(model.window(0).unwrap().tabs.len(), 2);
            assert_eq!(model.active(0), 1);
        } else {
            assert!(!took);
            assert_eq!(model.window(0).unwrap().tabs.len(), 1);
        }
    }

    /// A chord acts on the window it arrived in, not the primary one.
    #[test]
    fn an_app_chord_acts_on_its_own_window() {
        if !cfg!(target_os = "macos") {
            return;
        }
        let mut model = host();
        let other = model.open_window(model.tab(0, 0).expect("the tab"), 38.0);
        let mut rt = Runtime::new(model, crate::chrome::view, (800.0, 500.0), Env::new(true, 1.0));
        let key = format!("window-{other}");
        rt.set_window_key(Some(&key));
        rt.update(|model, tx| {
            let event = PhysicalInput::Key {
                key: Code::KeyT,
                mods: rune::Mods {
                    logo: true,
                    cmd: true,
                    ..rune::Mods::default()
                },
                pressed: true,
                repeat: false,
                text: None,
                consumed_mods: rune::Mods::default(),
            };
            assert!(on_physical(model, &event, tx));
        });
        assert_eq!(
            rt.state.window(other).unwrap().tabs.len(),
            2,
            "the chord opened its tab in another window"
        );
        assert_eq!(rt.state.window(0).unwrap().tabs.len(), 1);
    }

    /// The key goes through the pane's own menu item, not the chord, so this
    /// runs on every platform: a new local tab lands right after the active
    /// one and takes focus.
    #[test]
    fn a_new_tab_lands_after_the_active_one_and_takes_focus() {
        let mut model = host();
        crate::tabs::open(&mut model, 0);
        crate::tabs::open(&mut model, 0);
        assert_eq!(model.window(0).unwrap().tabs.len(), 3);
        assert!(crate::tabs::select(&mut model, 0, 1));
        // The menu's New Tab item, as a pick.
        context_action(&mut model, 0, "new-tab", &mut rune::Tx::default());
        assert_eq!(model.window(0).unwrap().tabs.len(), 4);
        assert_eq!(model.active(0), 2, "the new tab follows the active one");
    }

    fn sized(model: &mut Model) {
        let host = model.terminal.focus_primary_mut().unwrap();
        host.cell_px = (10, 20);
        host.cols = 80;
        host.rows = 24;
    }

    fn history(model: &mut Model) {
        let host = model.terminal.focus_primary_mut().unwrap();
        let mut bytes = Vec::new();
        for _ in 0..40 {
            bytes.extend_from_slice(b"line\r\n");
        }
        host.surface.inject_output(&bytes);
    }

    fn wheel(model: &mut Model, dx: f32, dy: f32, mods: rune::Mods) -> bool {
        on_wheel_mark(
            model,
            crate::chrome::PANE_MARK,
            WheelEvent::new(dx, dy).mods(mods),
            1.0,
            &mut Tx::default(),
        )
    }

    fn offset(model: &mut Model) -> usize {
        let host = model.terminal.focus_primary_mut().unwrap();
        host.render.update();
        host.render.display_offset()
    }

    #[test]
    fn a_program_on_alternate_scroll_keeps_the_wheel_and_hides_the_bar() {
        let mut model = host();
        sized(&mut model);
        history(&mut model);
        model
            .terminal
            .focus_primary_mut()
            .unwrap()
            .surface
            .inject_output(b"\x1b[?1049h\x1b[?1007h");
        assert!(wheel(&mut model, 0.0, 20.0, rune::Mods::default()));
        let host = model.terminal.focus_primary().unwrap();
        assert_eq!(
            host.scrollbar.active_until, 0.0,
            "the bar was not asked to show"
        );
        assert_eq!(host.scrollbar.opacity, 0.0);
        assert!(
            !model.shared.take_output().is_empty(),
            "the program received cursor keys instead"
        );
    }

    #[test]
    fn a_fraction_of_a_row_stays_in_the_remainder() {
        let mut model = host();
        sized(&mut model);
        history(&mut model);
        assert!(wheel(&mut model, 0.0, 2.0, rune::Mods::default()));
        let remainder = model.terminal.focus_primary().unwrap().wheel_remainder;
        assert!((remainder - 0.1).abs() < 1e-5, "{remainder}");
        assert_eq!(offset(&mut model), 0);
        assert!(model.shared.take_output().is_empty());
    }

    #[test]
    fn five_short_wheel_events_make_one_line() {
        let mut model = host();
        sized(&mut model);
        history(&mut model);
        for _ in 0..5 {
            assert!(wheel(&mut model, 0.0, 6.0, rune::Mods::default()));
        }
        let remainder = model.terminal.focus_primary().unwrap().wheel_remainder;
        assert!((remainder - 0.5).abs() < 1e-4, "{remainder}");
        assert_eq!(offset(&mut model), 1);
    }

    #[test]
    fn a_positive_wheel_moves_toward_history() {
        let mut model = host();
        sized(&mut model);
        history(&mut model);
        assert!(wheel(&mut model, 0.0, 20.0, rune::Mods::default()));
        assert!(offset(&mut model) > 0);
    }

    #[test]
    fn a_shifted_horizontal_notch_scrolls_off_macos() {
        let mut model = host();
        sized(&mut model);
        history(&mut model);
        let shift = rune::Mods {
            shift: true,
            ..rune::Mods::default()
        };
        assert!(wheel(&mut model, 40.0, 0.0, shift));
        let moved = offset(&mut model);
        if cfg!(target_os = "macos") {
            assert_eq!(moved, 0);
            assert_eq!(model.terminal.focus_primary().unwrap().wheel_remainder, 0.0);
        } else {
            assert_eq!(moved, 2);
        }
    }

    #[test]
    fn focus_loss_drops_the_wheel_fraction() {
        let mut model = host();
        sized(&mut model);
        assert!(wheel(&mut model, 0.0, 2.0, rune::Mods::default()));
        assert!(!on_physical(
            &mut model,
            &PhysicalInput::FocusLost,
            &mut Tx::default()
        ));
        assert_eq!(model.terminal.focus_primary().unwrap().wheel_remainder, 0.0);
        assert_eq!(model.terminal.focus_primary().unwrap().pointer, Pointer::Idle);
    }

    #[test]
    fn hit_testing_uses_the_drawn_pitch() {
        let mut model = host();
        {
            let host = model.terminal.focus_primary_mut().unwrap();
            host.cell_px = (15, 15);
            host.cols = 78;
            host.rows = 78;
        }
        let host = model.terminal.focus_primary().unwrap();
        let scale = 2.0;
        for i in 0..78 {
            let center = (i as f32 + 0.5) * 7.5;
            assert_eq!(
                core_input::cell_under(host, center, 0.0, scale),
                Some((i, 0))
            );
            assert_eq!(
                core_input::cell_under(host, 0.0, center, scale),
                Some((0, i))
            );
        }
        assert_eq!(core_input::cell_under(host, 588.5, 0.0, scale), None);
        assert_eq!(core_input::cell_under(host, 0.0, 588.5, scale), None);
    }

    fn gesture_at(
        model: &mut Model,
        phase: Phase,
        x: f32,
        y: f32,
        clicks: u32,
        mods: term_vt::Modifiers,
    ) -> core_terminal::LinkAction {
        let mark = model
            .terminal
            .focus_primary()
            .map(|host| host.mark)
            .unwrap_or(crate::chrome::PANE_MARK);
        let Some(host) = model.terminal.by_mark_mut(mark) else {
            return core_terminal::LinkAction::None;
        };
        let action = core_terminal::gesture(
            host,
            core_input::phase(phase),
            x,
            y,
            clicks,
            0,
            mods,
            1.0,
            true,
        );
        if let core_terminal::LinkAction::Confirm(uri) = &action {
            model.window_mut(0).unwrap().pending_link_open = Some(uri.clone());
        }
        action
    }

    fn select_hello(model: &mut Model) {
        sized(model);
        model
            .terminal
            .focus_primary_mut()
            .unwrap()
            .surface
            .inject_output(b"HELLO WORLD");
        // Pitch is 10. Column 0's left half, then column 4's right half.
        gesture_at(model, Phase::Down, 1.0, 1.0, 1, term_vt::Modifiers::empty());
        gesture_at(
            model,
            Phase::Move,
            47.0,
            1.0,
            1,
            term_vt::Modifiers::empty(),
        );
        gesture_at(model, Phase::Up, 47.0, 1.0, 1, term_vt::Modifiers::empty());
    }

    #[test]
    fn a_drag_selects_the_cells_under_the_pointer() {
        let mut model = host();
        select_hello(&mut model);
        let text = model
            .terminal
            .focus_primary()
            .unwrap()
            .surface
            .selection_text()
            .unwrap_or_default();
        assert!(text.contains("HELLO"), "{text:?}");
        assert!(!text.contains("WORLD"), "{text:?}");
        assert_eq!(model.terminal.focus_primary().unwrap().pointer, Pointer::Idle);
    }

    #[test]
    fn two_clicks_select_the_word() {
        let mut model = host();
        sized(&mut model);
        model
            .terminal
            .focus_primary_mut()
            .unwrap()
            .surface
            .inject_output(b"HELLO WORLD");
        gesture_at(
            &mut model,
            Phase::Down,
            11.0,
            1.0,
            2,
            term_vt::Modifiers::empty(),
        );
        gesture_at(
            &mut model,
            Phase::Up,
            11.0,
            1.0,
            2,
            term_vt::Modifiers::empty(),
        );
        let text = model
            .terminal
            .focus_primary()
            .unwrap()
            .surface
            .selection_text()
            .unwrap_or_default();
        assert!(text.contains("HELLO"), "{text:?}");
        assert!(!text.contains("WORLD"), "{text:?}");
    }

    #[test]
    fn three_clicks_select_the_line() {
        let mut model = host();
        sized(&mut model);
        model
            .terminal
            .focus_primary_mut()
            .unwrap()
            .surface
            .inject_output(b"HELLO WORLD");
        gesture_at(
            &mut model,
            Phase::Down,
            11.0,
            1.0,
            3,
            term_vt::Modifiers::empty(),
        );
        gesture_at(
            &mut model,
            Phase::Up,
            11.0,
            1.0,
            3,
            term_vt::Modifiers::empty(),
        );
        let text = model
            .terminal
            .focus_primary()
            .unwrap()
            .surface
            .selection_text()
            .unwrap_or_default();
        assert!(text.contains("HELLO WORLD"), "{text:?}");
    }

    #[test]
    fn a_backwards_drag_includes_the_first_column() {
        let mut model = host();
        sized(&mut model);
        model
            .terminal
            .focus_primary_mut()
            .unwrap()
            .surface
            .inject_output(b"ABCDEF");
        gesture_at(
            &mut model,
            Phase::Down,
            55.0,
            1.0,
            1,
            term_vt::Modifiers::empty(),
        );
        gesture_at(
            &mut model,
            Phase::Up,
            1.0,
            1.0,
            1,
            term_vt::Modifiers::empty(),
        );
        let text = model
            .terminal
            .focus_primary()
            .unwrap()
            .surface
            .selection_text()
            .unwrap_or_default();
        assert!(text.starts_with('A'), "{text:?}");
    }

    #[test]
    fn a_mouse_report_does_not_start_a_selection() {
        let mut model = host();
        sized(&mut model);
        model
            .terminal
            .focus_primary_mut()
            .unwrap()
            .surface
            .inject_output(b"HELLO\x1b[?1000h\x1b[?1006h");
        gesture_at(
            &mut model,
            Phase::Down,
            1.0,
            1.0,
            1,
            term_vt::Modifiers::empty(),
        );
        gesture_at(
            &mut model,
            Phase::Up,
            21.0,
            1.0,
            1,
            term_vt::Modifiers::empty(),
        );
        assert!(model
            .terminal
            .focus_primary()
            .unwrap()
            .surface
            .selection_text()
            .is_none());
        assert!(model.shared.take_output().starts_with(b"\x1b[<"));
    }

    #[test]
    fn shift_selects_while_the_program_wants_the_mouse() {
        let mut model = host();
        sized(&mut model);
        model
            .terminal
            .focus_primary_mut()
            .unwrap()
            .surface
            .inject_output(b"HELLO\x1b[?1000h\x1b[?1006h");
        gesture_at(
            &mut model,
            Phase::Down,
            1.0,
            1.0,
            1,
            term_vt::Modifiers::SHIFT,
        );
        gesture_at(
            &mut model,
            Phase::Up,
            47.0,
            1.0,
            1,
            term_vt::Modifiers::SHIFT,
        );
        let text = model
            .terminal
            .focus_primary()
            .unwrap()
            .surface
            .selection_text()
            .unwrap_or_default();
        assert!(text.contains("HELLO"), "{text:?}");
        assert!(model.shared.take_output().is_empty());
    }

    #[test]
    fn mod_click_opens_link_without_mouse_report() {
        let mut model = host();
        sized(&mut model);
        {
            let host = model.terminal.focus_primary_mut().unwrap();
            host.surface.inject_output(
                b"\x1b]8;;https://example.com\x07link\x1b]8;;\x07\x1b[?1000h\x1b[?1006h",
            );
            host.render.update();
        }
        let mods = if cfg!(target_os = "macos") {
            term_vt::Modifiers::SUPER
        } else {
            term_vt::Modifiers::CTRL
        };
        assert_eq!(
            gesture_at(&mut model, Phase::Down, 1.0, 1.0, 1, mods),
            core_terminal::LinkAction::Open("https://example.com".into())
        );
        assert!(
            !model.shared.take_output().starts_with(b"\x1b[<"),
            "mod+click must not produce mouse report"
        );
        assert!(model
            .terminal
            .focus_primary()
            .unwrap()
            .surface
            .selection_text()
            .is_none());
    }

    #[test]
    fn hover_probe_caches_by_cell() {
        let mut model = host();
        sized(&mut model);
        {
            let host = model.terminal.focus_primary_mut().unwrap();
            host.surface
                .inject_output(b"\x1b]8;;https://example.com\x07link\x1b]8;;\x07");
            host.render.update();
        }
        let mark = crate::chrome::PANE_MARK;
        let mut point = PointerEvent::default();
        point.x = 1.0;
        point.y = 1.0;
        on_pointer_move_mark(&mut model, mark, point, 1.0, &mut Tx::default());
        let probe = model.terminal.focus_primary().and_then(|h| h.hover_probe.clone());
        assert!(probe.is_some());
        let mut point = PointerEvent::default();
        point.x = 2.0;
        point.y = 2.0;
        on_pointer_move_mark(&mut model, mark, point, 1.0, &mut Tx::default());
        assert_eq!(
            model.terminal.focus_primary().and_then(|h| h.hover_probe.clone()),
            probe
        );
    }

    fn with_link(model: &mut Model, uri: &str) {
        let host = model.terminal.focus_primary_mut().unwrap();
        host.surface
            .inject_output(format!("\x1b]8;;{uri}\x07link\x1b]8;;\x07").as_bytes());
        host.render.update();
    }

    #[test]
    fn a_right_click_on_a_link_stores_it_for_the_menu() {
        let mut model = host();
        sized(&mut model);
        with_link(&mut model, "https://example.com");
        let mut point = PointerEvent::default();
        point.x = 1.0;
        point.y = 1.0;
        on_secondary_mark(
            &mut model,
            crate::chrome::PANE_MARK,
            point,
            1.0,
            &mut Tx::default(),
        );
        assert_eq!(
            model.window(0).unwrap().menu_link.as_ref().map(|link| link.uri.as_str()),
            Some("https://example.com")
        );
    }

    #[test]
    fn the_pane_menu_offers_edit_profile() {
        let mut rt = Runtime::new(
            host(),
            crate::chrome::view,
            (800.0, 500.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let pane = rt
            .elements()
            .into_iter()
            .find(|el| el.key.as_deref() == Some("pane"))
            .expect("pane");
        rt.secondary_down(pane.rect[0] + 2.0, pane.rect[1] + 2.0);
        rt.secondary_up(pane.rect[0] + 2.0, pane.rect[1] + 2.0);
        rt.frame(0.0);
        rt.resolve_popup(Some("edit-profile"))
            .expect("Edit Profile item");
    }

    /// Picking Reset Pane from the pane menu wipes the pane through the whole
    /// dispatch chain: hit test, popup, callback, context_action.
    #[test]
    fn reset_pane_from_the_menu_wipes_the_pane() {
        let mut rt = Runtime::new(
            host(),
            crate::chrome::view,
            (800.0, 500.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|model, _tx| {
            let surface = model.terminal.focus_primary().unwrap().surface.id();
            model
                .terminal
                .get(surface)
                .unwrap()
                .surface
                .inject_output(b"one\r\ntwo\r\nthree");
        });
        rt.frame(0.0);
        let pane = rt
            .elements()
            .into_iter()
            .find(|el| el.key.as_deref() == Some("pane"))
            .expect("pane");
        rt.secondary_down(pane.rect[0] + 2.0, pane.rect[1] + 2.0);
        rt.secondary_up(pane.rect[0] + 2.0, pane.rect[1] + 2.0);
        rt.frame(0.0);
        rt.resolve_popup(Some("reset-pane")).expect("Reset Pane item");
        rt.frame(0.0);
        rt.update(|model, _tx| {
            let dump = model.terminal.focus_primary().unwrap().surface.serialize();
            assert!(!dump.contains("three"), "the pane was not wiped: {dump:?}");
        });
    }

    #[test]
    fn copy_link_from_the_menu_copies_the_uri() {
        let board = rune::clipboard::memory();
        let mut rt = Runtime::new(
            host(),
            crate::chrome::view,
            (800.0, 500.0),
            Env::new(true, 1.0),
        );
        rt.use_clipboard(&board);
        rt.frame(0.0);
        rt.update(|model, _tx| with_link(model, "https://example.com"));
        rt.frame(0.0);
        let pane = rt
            .elements()
            .into_iter()
            .find(|el| el.key.as_deref() == Some("pane"))
            .expect("pane");
        rt.secondary_down(pane.rect[0] + 2.0, pane.rect[1] + 2.0);
        rt.secondary_up(pane.rect[0] + 2.0, pane.rect[1] + 2.0);
        rt.frame(0.0);
        rt.resolve_popup(Some("copy-link")).expect("Copy Link item");
        assert_eq!(
            board.text().as_deref().map(|text| text.as_str()),
            Some("https://example.com")
        );
    }

    #[test]
    fn open_link_from_the_menu_uses_the_same_scheme_policy() {
        let mut model = host();
        sized(&mut model);
        with_link(&mut model, "file:///tmp/x");
        let mut point = PointerEvent::default();
        point.x = 1.0;
        point.y = 1.0;
        on_secondary_mark(
            &mut model,
            crate::chrome::PANE_MARK,
            point,
            1.0,
            &mut Tx::default(),
        );
        context_action(
            &mut model,
            crate::chrome::PANE_MARK,
            "open-link",
            &mut Tx::default(),
        );
        assert_eq!(model.window(0).unwrap().pending_link_open.as_deref(), Some("file:///tmp/x"));
        assert!(model.window(0).unwrap().menu_link.is_none());
    }

    #[test]
    fn holding_the_open_modifier_shows_the_link_address() {
        let mut rt = Runtime::new(
            host(),
            crate::chrome::view,
            (800.0, 500.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|model, _tx| with_link(model, "https://example.com"));
        rt.frame(0.0);
        let pane = rt
            .elements()
            .into_iter()
            .find(|el| el.key.as_deref() == Some("pane"))
            .expect("pane");
        rt.pointer_move(pane.rect[0] + 2.0, pane.rect[1] + 2.0);
        rt.frame(0.0);
        assert!(rt.find("link-address").is_none(), "no label without Cmd");
        rt.update(|model, _tx| {
            model
                .terminal
                .set_held_mods(core_input::mods_of(rune::Mods {
                    logo: cfg!(target_os = "macos"),
                    ctrl: !cfg!(target_os = "macos"),
                    ..rune::Mods::default()
                }));
        });
        rt.frame(0.0);
        assert!(
            rt.find("link-address").is_some(),
            "the address is shown while Cmd is held"
        );
    }

    fn copy_mods() -> rune::Mods {
        if cfg!(target_os = "macos") {
            rune::Mods {
                logo: true,
                cmd: true,
                ..rune::Mods::default()
            }
        } else {
            rune::Mods {
                ctrl: true,
                shift: true,
                ..rune::Mods::default()
            }
        }
    }

    #[test]
    fn the_copy_chord_writes_nothing_to_the_shell() {
        let mut model = host();
        select_hello(&mut model);
        assert!(press(
            &mut model,
            Code::KeyC,
            copy_mods(),
            None,
            rune::Mods::default()
        ));
        assert!(model.shared.take_output().is_empty());
        let text = model
            .terminal
            .focus_primary()
            .unwrap()
            .surface
            .selection_text()
            .unwrap_or_default();
        assert!(text.contains("HELLO"), "{text:?}");
    }

    #[test]
    fn paste_reaches_the_shell() {
        let mut model = host();
        crate::selection::on_paste(&mut model, "pasted", &mut Tx::default());
        assert_eq!(model.shared.take_output(), b"pasted");
    }

    #[test]
    fn a_key_in_a_second_tab_reaches_that_tab() {
        let mut rt = Runtime::new(
            host(),
            crate::chrome::view,
            (800.0, 500.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let (x, y) = rt.find("tab-new").expect("new tab");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        let shown = rt
            .state
            .terminal
            .focus_primary()
            .expect("shown shell")
            .surface
            .id();
        rt.physical_input(PhysicalInput::Key {
            key: Code::KeyA,
            mods: rune::Mods::default(),
            pressed: true,
            repeat: false,
            text: Some("a".to_owned()),
            consumed_mods: rune::Mods::default(),
        });
        rt.frame(0.0);
        assert_eq!(rt.state.shared.take_output(), b"a");
        assert_eq!(rt.state.shared.take_output_surface(), Some(shown));
    }

    #[test]
    fn a_keyboard_tab_switch_leaves_the_pane_focused() {
        let mut rt = Runtime::new(
            host(),
            crate::chrome::view,
            (800.0, 500.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let (x, y) = rt.find("pane").expect("pane");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        // A key in the pane makes the focus keyboard-driven.
        rt.physical_input(PhysicalInput::Key {
            key: Code::KeyA,
            mods: rune::Mods::default(),
            pressed: true,
            repeat: false,
            text: Some("a".to_owned()),
            consumed_mods: rune::Mods::default(),
        });
        rt.frame(0.0);
        rt.physical_input(PhysicalInput::Key {
            key: Code::KeyT,
            mods: rune::Mods {
                cmd: true,
                logo: true,
                ..rune::Mods::default()
            },
            pressed: true,
            repeat: false,
            text: None,
            consumed_mods: rune::Mods::default(),
        });
        rt.frame(0.0);
        assert_eq!(rt.state.active(0), 1);
        let panes: Vec<_> = rt
            .elements()
            .into_iter()
            .filter(|el| el.key.as_deref() == Some("pane"))
            .collect();
        // A remounted pane would fade the last shell out over the new one.
        assert_eq!(panes.len(), 1, "the old pane is still drawn");
        assert!(!panes[0].exiting);
        assert!(panes[0].focused, "the pane should hold keyboard focus");
        assert!(!panes[0].focus_visible, "the pane draws no focus ring");
    }

    #[test]
    fn the_pane_holds_focus_after_a_tab_switch() {
        let mut rt = Runtime::new(
            host(),
            crate::chrome::view,
            (800.0, 500.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let (x, y) = rt.find("tab-new").expect("new tab");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert_eq!(rt.state.active(0), 1);
        let pane = rt
            .elements()
            .into_iter()
            .find(|el| el.key.as_deref() == Some("pane"))
            .expect("pane");
        assert!(pane.focused, "the pane should hold keyboard focus");
    }

    #[test]
    fn the_paste_chord_reads_the_clipboard_into_the_shell() {
        let board = rune::clipboard::memory();
        board.set_text("pasted");
        let mut rt = Runtime::new(
            host(),
            crate::chrome::view,
            (800.0, 500.0),
            Env::new(true, 1.0),
        );
        rt.use_clipboard(&board);
        rt.frame(0.0);
        let (x, y) = rt.find("pane").expect("pane");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        rt.physical_input(PhysicalInput::Key {
            key: Code::KeyV,
            mods: copy_mods(),
            pressed: true,
            repeat: false,
            text: None,
            consumed_mods: rune::Mods::default(),
        });
        rt.frame(0.0);
        rt.frame(0.0);
        assert_eq!(rt.state.shared.take_output(), b"pasted");
    }

    #[test]
    fn focus_loss_clears_pointer_hover_and_selection_state() {
        let mut model = host();
        select_hello(&mut model);
        {
            let host = model.terminal.focus_primary_mut().unwrap();
            host.wheel_remainder = 0.3;
            host.pointer = Pointer::Held {
                button: 0,
                selecting: true,
            };
            host.hover_link = Some(crate::hyperlink::HoverLink {
                line: 0,
                uri: "https://example.com".to_string(),
                spans: vec![crate::hyperlink::LinkSpan {
                    line: 0,
                    start: 0,
                    end: 1,
                }],
            });
            host.hover_probe = Some((0, 0, None));
        }
        assert!(!on_physical(
            &mut model,
            &PhysicalInput::FocusLost,
            &mut Tx::default()
        ));
        let host = model.terminal.focus_primary().unwrap();
        assert_eq!(host.wheel_remainder, 0.0);
        assert_eq!(host.pointer, Pointer::Idle);
        assert!(host.hover_link.is_none());
        assert!(host.hover_probe.is_none());
    }

    #[test]
    fn mod_click_on_risky_link_requests_confirmation() {
        let mut model = host();
        sized(&mut model);
        {
            let host = model.terminal.focus_primary_mut().unwrap();
            host.surface
                .inject_output(b"\x1b]8;;file:///tmp/x\x07link\x1b]8;;\x07");
            host.render.update();
        }
        let mods = if cfg!(target_os = "macos") {
            term_vt::Modifiers::SUPER
        } else {
            term_vt::Modifiers::CTRL
        };
        gesture_at(&mut model, Phase::Down, 1.0, 1.0, 1, mods);
        assert_eq!(model.window(0).unwrap().pending_link_open.as_deref(), Some("file:///tmp/x"));
        assert!(model.shared.take_output().is_empty());
        assert!(model
            .terminal
            .focus_primary()
            .unwrap()
            .surface
            .selection_text()
            .is_none());
    }

    #[test]
    fn a_right_click_reaches_a_mouse_program_only_when_the_setting_says() {
        let mut model = host();
        sized(&mut model);
        model
            .terminal
            .focus_primary_mut()
            .unwrap()
            .surface
            .inject_output(b"HELLO\x1b[?1000h\x1b[?1006h");
        let mut point = PointerEvent::default();
        point.x = 1.0;
        point.y = 1.0;
        let mark = crate::chrome::PANE_MARK;
        on_secondary_mark(&mut model, mark, point, 1.0, &mut Tx::default());
        assert!(model.shared.take_output().is_empty(), "the menu takes it");
        model.config.settings.report_right_click = true;
        on_secondary_mark(&mut model, mark, point, 1.0, &mut Tx::default());
        let out = model.shared.take_output();
        assert!(
            out.windows(3).any(|w| w == b"\x1b[<"),
            "expected mouse report, got {out:?}"
        );
    }

    #[test]
    fn a_program_captured_drag_reports_press_and_release_without_selection() {
        let mut model = host();
        sized(&mut model);
        model
            .terminal
            .focus_primary_mut()
            .unwrap()
            .surface
            .inject_output(b"HELLO WORLD\x1b[?1000h\x1b[?1006h");
        let mods = term_vt::Modifiers::empty();
        gesture_at(&mut model, Phase::Down, 1.0, 1.0, 1, mods);
        assert_eq!(
            model.terminal.focus_primary().unwrap().pointer,
            Pointer::Held {
                button: 0,
                selecting: false
            }
        );
        gesture_at(&mut model, Phase::Move, 21.0, 1.0, 1, mods);
        gesture_at(&mut model, Phase::Up, 21.0, 1.0, 1, mods);
        let out = model.shared.take_output();
        let reports = out.windows(3).filter(|w| *w == b"\x1b[<").count();
        assert!(
            reports >= 2,
            "expected press/release mouse reports, got {reports} in {out:?}"
        );
        assert!(model
            .terminal
            .focus_primary()
            .unwrap()
            .surface
            .selection_text()
            .is_none());
        assert_eq!(model.terminal.focus_primary().unwrap().pointer, Pointer::Idle);
    }

    #[test]
    fn local_selection_update_outside_grid_keeps_last_in_bounds_extent() {
        let mut model = host();
        sized(&mut model);
        model
            .terminal
            .focus_primary_mut()
            .unwrap()
            .surface
            .inject_output(b"HELLO WORLD");
        gesture_at(
            &mut model,
            Phase::Down,
            1.0,
            1.0,
            1,
            term_vt::Modifiers::empty(),
        );
        gesture_at(
            &mut model,
            Phase::Move,
            47.0,
            1.0,
            1,
            term_vt::Modifiers::empty(),
        );
        gesture_at(
            &mut model,
            Phase::Move,
            5000.0,
            5000.0,
            1,
            term_vt::Modifiers::empty(),
        );
        gesture_at(
            &mut model,
            Phase::Up,
            5000.0,
            5000.0,
            1,
            term_vt::Modifiers::empty(),
        );
        let text = model
            .terminal
            .focus_primary()
            .unwrap()
            .surface
            .selection_text()
            .unwrap_or_default();
        assert!(text.contains("HELLO"), "{text:?}");
        assert!(!text.contains("WORLD"), "{text:?}");
    }
}
