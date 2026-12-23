//! The client side of tmux control mode: what to send, and the windows and
//! pane output the replies and notifications add up to.

use super::{parse_layout, Event, Parser};
use crate::layout::{Axis, Layout};

/// The first line of a window listing. tmux numbers its replies but does not
/// say which command they answer, so each listing names itself.
const WINDOW: &str = "rune-window ";
/// Announces the `capture-pane` reply that follows it on the same line.
const CAPTURE: &str = "rune-capture ";
/// Announces the `show-options` reply that follows: the option's name.
const OPTION: &str = "rune-option ";

/// Command listing every window with the fields [`Window`] carries.
pub const LIST_WINDOWS: &str =
    "list-windows -F \"rune-window #{window_id} #{window_index} #{window_active} \
                                #{pane_id} #{window_layout} #{window_name}\"\n";

/// One window from a tmux listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
    /// tmux's window id.
    pub id: u32,
    /// The number tmux shows for the window, which the user can change.
    pub index: u32,
    /// Window name.
    pub name: String,
    /// The session's current window.
    pub active: bool,
    /// The active pane's id.
    pub active_pane: u32,
    /// Panes and dividers in tmux's order.
    pub layout: Layout,
}

/// What the control client learned from tmux.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Update {
    /// Bytes for a pane's terminal, in the order tmux wrote them.
    Output {
        /// Pane that wrote it.
        pane: u32,
        /// Output bytes.
        bytes: Vec<u8>,
    },
    /// Every window of the attached session, in tmux's order.
    Windows(Vec<Window>),
    /// The session became current or was renamed.
    Session(String),
    /// A global option's value, from the `show-options` sent on attach.
    /// `None` when the server did not know the option.
    Option { name: String, value: Option<String> },
    /// The control link ended, with a reason when tmux sent one.
    Exit(Option<String>),
}

/// The global options the attach depends on, asked once per link. Each ask is
/// announced by a `rune-option <name>` marker, so its answer names itself.
pub const SHOW_OPTIONS: &[&str] = &["allow-passthrough", "focus-events", "set-clipboard"];

/// Set every option in [`SHOW_OPTIONS`] on, then ask each back. The marker
/// before an ask names its answer, so a failed set is not taken for a failed
/// ask.
fn set_and_show_options() -> String {
    let mut out = String::new();
    for name in SHOW_OPTIONS {
        out.push_str(&format!("set-option -g {name} on\n"));
    }
    for name in SHOW_OPTIONS {
        out.push_str(&format!(
            "display -p \"{OPTION}{name}\"\nshow-options -g -v {name}\n"
        ));
    }
    out
}

/// Turns control-mode events into updates and commands to write back.
#[derive(Default)]
pub struct Client {
    parser: Parser,
    windows: Vec<Window>,
    /// Redraw every pane from the next listing: their screens predate this client.
    capture_all: bool,
    /// The pane the next reply is a capture of, and its cursor.
    capture: Option<(u32, u16, u16)>,
    commands: String,
    /// The option whose value the next reply carries, from its marker.
    option: Option<&'static str>,
}

impl Client {
    /// Advance the parser with control-mode bytes; returns the updates.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Update> {
        let mut updates = Vec::new();
        for event in self.parser.feed(bytes) {
            self.event(event, &mut updates);
        }
        updates
    }

    /// Commands the notifications called for, to write to tmux's stdin.
    pub fn take_commands(&mut self) -> String {
        std::mem::take(&mut self.commands)
    }

    /// Set the options the attach depends on and ask them back, so a wrong
    /// value is only reported when the server would not take the fix. Call
    /// once, when the link starts; the replies arrive as [`Update::Option`].
    pub fn request_options(&mut self) {
        self.commands.push_str(&set_and_show_options());
    }

    fn event(&mut self, event: Event, updates: &mut Vec<Update>) {
        match event {
            Event::Reply { client: false, .. } => {}
            Event::Reply { ok, lines, .. } => {
                if let Some((pane, x, y)) = self.capture.take() {
                    if ok {
                        updates.push(Update::Output {
                            pane,
                            bytes: redraw(&lines, x, y),
                        });
                    }
                    return;
                }
                // The reply after an option's marker is that option's value,
                // or its failure. Any other reply names nothing and is left
                // alone: it may answer a command sent outside this client.
                if let Some(name) = self.option.take() {
                    let value = ok
                        .then(|| lines.first())
                        .flatten()
                        .and_then(|line| std::str::from_utf8(line).ok())
                        .map(str::to_owned);
                    updates.push(Update::Option {
                        name: name.to_owned(),
                        value,
                    });
                    return;
                }
                if !ok {
                    return;
                }
                let Some(first) = lines.first() else {
                    return;
                };
                if let Some(name) = first.strip_prefix(OPTION.as_bytes()) {
                    self.option = SHOW_OPTIONS.iter().copied().find(|one| one.as_bytes() == name);
                    return;
                }
                if let Some(rest) = first.strip_prefix(CAPTURE.as_bytes()) {
                    self.capture = parse_capture(rest);
                } else if first.starts_with(WINDOW.as_bytes()) {
                    self.windows = lines.iter().filter_map(|line| parse_window(line)).collect();
                    if std::mem::take(&mut self.capture_all) {
                        for window in &self.windows {
                            for pane in panes(&window.layout) {
                                self.commands.push_str(&capture(pane));
                            }
                        }
                    }
                    updates.push(Update::Windows(self.windows.clone()));
                }
            }
            Event::Output { pane, bytes } => updates.push(Update::Output { pane, bytes }),
            Event::WindowAdd(_) => self.commands.push_str(LIST_WINDOWS),
            Event::SessionChanged { name, .. } => {
                self.capture_all = true;
                self.commands.push_str(LIST_WINDOWS);
                updates.push(Update::Session(name));
            }
            Event::SessionRenamed(name) => updates.push(Update::Session(name)),
            Event::WindowClose(id) => {
                let before = self.windows.len();
                self.windows.retain(|window| window.id != id);
                if self.windows.len() != before {
                    updates.push(Update::Windows(self.windows.clone()));
                }
            }
            Event::WindowRenamed { window, name } => {
                self.change(window, updates, |w| w.name = name);
            }
            Event::Layout { window, layout } => {
                // A resized pane is redrawn from tmux: this copy's own reflow can
                // pull back history tmux does not.
                if let Some(old) = self.windows.iter().find(|one| one.id == window) {
                    let before = sizes(&old.layout);
                    for (pane, size) in sizes(&layout) {
                        if before.iter().any(|(id, was)| *id == pane && *was != size) {
                            self.commands.push_str(&capture(pane));
                        }
                    }
                }
                self.change(window, updates, |w| w.layout = layout);
            }
            Event::WindowPaneChanged { window, pane } => {
                self.change(window, updates, |w| w.active_pane = pane);
            }
            Event::SessionWindowChanged { window, .. } => {
                // A window the listing has not brought yet waits for it, as in
                // `change`: a degraded listing here would eat a pending
                // new-window and clear the selection report re-asserts.
                if self.windows.iter().any(|one| one.id == window) {
                    for one in &mut self.windows {
                        one.active = one.id == window;
                    }
                    updates.push(Update::Windows(self.windows.clone()));
                }
            }
            Event::Exit(reason) => updates.push(Update::Exit(reason)),
        }
    }

    /// A window the listing has not brought yet waits for it.
    fn change(&mut self, id: u32, updates: &mut Vec<Update>, f: impl FnOnce(&mut Window)) {
        if let Some(window) = self.windows.iter_mut().find(|window| window.id == id) {
            f(window);
            updates.push(Update::Windows(self.windows.clone()));
        }
    }
}

/// `@0 1 %0 a87d,100x30,0,0,0 vim notes.md` after the marker.
fn parse_window(line: &[u8]) -> Option<Window> {
    let text = std::str::from_utf8(line.strip_prefix(WINDOW.as_bytes())?).ok()?;
    let mut words = text.splitn(6, ' ');
    let id = words.next()?.strip_prefix('@')?.parse().ok()?;
    let index = words.next()?.parse().ok()?;
    let active = words.next()? == "1";
    let active_pane = words.next()?.strip_prefix('%')?.parse().ok()?;
    let layout = parse_layout(words.next()?)?;
    let name = words.next().unwrap_or("").to_owned();
    Some(Window {
        id,
        index,
        name,
        active,
        active_pane,
        layout,
    })
}

/// `%3 12 4`. A pane that is gone prints its formats empty.
fn parse_capture(rest: &[u8]) -> Option<(u32, u16, u16)> {
    let text = std::str::from_utf8(rest).ok()?;
    let mut words = text.split(' ');
    let pane = words.next()?.strip_prefix('%')?.parse().ok()?;
    Some((
        pane,
        words.next()?.parse().ok()?,
        words.next()?.parse().ok()?,
    ))
}

/// The captured screen, then the cursor where tmux has it. ED 0 from the
/// top: ED 2 would push the old screen into this copy's history.
fn redraw(lines: &[Vec<u8>], x: u16, y: u16) -> Vec<u8> {
    // Reset first: ED clears with the current background, which may be a
    // leftover from the pane's own output, and -N keeps each line full-width
    // so the pane's edge backgrounds survive the capture.
    let mut bytes = b"\x1b[0m\x1b[H\x1b[J".to_vec();
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            bytes.extend_from_slice(b"\r\n");
        }
        bytes.extend_from_slice(line);
    }
    bytes.extend_from_slice(format!("\x1b[0m\x1b[{};{}H", y + 1, x + 1).as_bytes());
    bytes
}

/// Pane ids in stream order from a layout.
pub fn panes(layout: &Layout) -> Vec<u32> {
    sizes(layout).into_iter().map(|(pane, _)| pane).collect()
}

/// Each pane and its size in cells.
pub fn sizes(layout: &Layout) -> Vec<(u32, (u16, u16))> {
    match layout {
        Layout::Pane { id, cols, rows } => vec![(*id, (*cols, *rows))],
        Layout::Split { children, .. } => children.iter().flat_map(sizes).collect(),
    }
}

/// The pane's screen as it is now, announced by its marker. Two lines, not a
/// `;` list: rmux answers a list in one block.
pub fn capture(pane: u32) -> String {
    format!(
        "display -p -t %{pane} \"rune-capture #{{pane_id}} #{{cursor_x}} #{{cursor_y}}\"\n\
         capture-pane -p -e -N -t %{pane}\n"
    )
}

/// Wrap an escape sequence so tmux with `allow-passthrough` sends it to the
/// outer terminal. tmux expects `ESC P tmux;` and doubles every ESC inside.
pub fn passthrough(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + 16);
    out.extend_from_slice(b"\x1bPtmux;");
    for byte in bytes {
        out.push(*byte);
        if *byte == 0x1b {
            out.push(0x1b);
        }
    }
    out.extend_from_slice(b"\x1b\\");
    out
}

/// One key by tmux's name, so the multiplexer encodes it for the pane's own
/// terminal type instead of taking the client's bytes literally.
pub fn send_key(pane: u32, name: &str) -> String {
    format!("send-keys -t %{pane} {name}\n")
}

/// Input for a pane, as hex so no byte is taken for tmux syntax. Long input is
/// several commands.
pub fn send_keys(pane: u32, bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.chunks(256) {
        out.push_str(&format!("send-keys -t %{pane} -H"));
        for byte in chunk {
            out.push_str(&format!(" {byte:02x}"));
        }
        out.push('\n');
    }
    out
}

/// Command reporting the cell size to tmux.
pub fn refresh_client(cols: u16, rows: u16) -> String {
    format!("refresh-client -C {cols}x{rows}\n")
}

/// Command selecting a window and pane.
pub fn select(window: u32, pane: u32) -> String {
    format!("select-window -t @{window} ; select-pane -t %{pane}\n")
}

/// The pane's width for a side-by-side split, or its height for a stacked one.
/// tmux moves the pane's right or bottom edge, and the column or row it heads
/// goes with it.
pub fn resize_pane(pane: u32, axis: Axis, cells: u16) -> String {
    let flag = match axis {
        Axis::Horizontal => 'x',
        Axis::Vertical => 'y',
    };
    format!("resize-pane -t %{pane} -{flag} {cells}\n")
}

/// Command selecting a window with a layout.
pub fn select_layout(window: u32, layout: &Layout) -> String {
    format!(
        "select-layout -t @{window} '{}'\n",
        super::layout_text(layout)
    )
}

/// Command closing a pane.
pub fn kill_pane(pane: u32) -> String {
    format!("kill-pane -t %{pane}\n")
}

/// Command closing a window.
pub fn kill_window(window: u32) -> String {
    format!("kill-window -t @{window}\n")
}

/// Command creating a window.
pub fn new_window() -> String {
    "new-window\n".to_owned()
}

/// Command splitting a pane on an axis.
pub fn split_window(pane: u32, axis: Axis) -> String {
    let flag = match axis {
        Axis::Horizontal => 'h',
        Axis::Vertical => 'v',
    };
    format!("split-window -{flag} -t %{pane}\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passthrough_doubles_the_inner_escape() {
        assert_eq!(
            passthrough(b"\x1b]0;title\x07"),
            b"\x1bPtmux;\x1b\x1b]0;title\x07\x1b\\"
        );
    }

    /// rmux sends %session-window-changed for a new window before
    /// %window-add, so the cache still lacks it: the notification must wait
    /// for the listing instead of pushing a degraded one.
    #[test]
    fn a_window_change_for_an_unknown_window_waits_for_the_listing() {
        let mut client = Client::default();
        let updates = client.feed(
            b"%begin 1 271 1\nrune-window @0 0 1 %0 b25d,80x24,0,0,0 win0\n%end 1 271 1\n",
        );
        assert_eq!(updates.len(), 1, "{updates:?}");
        // The new window's notification, before its window-add: no update.
        assert_eq!(
            client.feed(b"%session-window-changed $0 @1\n%window-add @1\n"),
            Vec::new(),
            "an unknown window must not push a degraded listing"
        );
        assert!(
            client.take_commands().contains("list-windows"),
            "the window-add still asks for the listing"
        );
        // A change for a window the cache knows still flags and pushes.
        assert_eq!(client.feed(b"%session-window-changed $0 @0\n").len(), 1);
        // The listing the window-add asked for brings the new window.
        let updates = client.feed(
            b"%begin 2 272 1\n\
              rune-window @0 0 0 %0 b25d,80x24,0,0,0 win0\n\
              rune-window @1 1 1 %1 b261,80x24,0,0,1 win1\n\
              %end 2 272 1\n",
        );
        assert_eq!(updates.len(), 1, "{updates:?}");
        match &updates[0] {
            Update::Windows(windows) => {
                assert_eq!(windows.len(), 2);
                assert!(windows.iter().any(|w| w.id == 1 && w.active));
            }
            other => panic!("expected a listing, got {other:?}"),
        }
    }

    #[test]
    fn set_then_show_options_reports_only_the_ask() {
        let mut client = Client::default();
        client.request_options();
        let commands = client.take_commands();
        assert!(commands.contains("set-option -g focus-events on\n"), "{commands}");
        assert!(
            commands.contains(
                "display -p \"rune-option focus-events\"\nshow-options -g -v focus-events\n"
            ),
            "{commands}"
        );
        // A failed set-option is silent; the ask after it reports the option.
        for n in 1..=3 {
            assert_eq!(
                client.feed(format!("%begin {n} 27{n} 1\n%error unknown option\n%end {n} 27{n} 1\n").as_bytes()),
                Vec::new(),
                "failed set-option {n} must not report"
            );
        }
        assert_eq!(
            client.feed(
                b"%begin 4 274 1\nrune-option allow-passthrough\n%end 4 274 1\n\
                  %begin 5 275 1\non\n%end 5 275 1\n"
            ),
            vec![Update::Option {
                name: "allow-passthrough".to_owned(),
                value: Some("on".to_owned()),
            }]
        );
        assert_eq!(
            client.feed(
                b"%begin 6 276 1\nrune-option focus-events\n%end 6 276 1\n\
                  %begin 7 277 1\nunknown option\n%error 7 277 1\n"
            ),
            vec![Update::Option {
                name: "focus-events".to_owned(),
                value: None,
            }]
        );
    }

    #[test]
    fn a_failed_reply_from_another_command_is_not_taken_for_an_option() {
        let mut client = Client::default();
        client.request_options();
        client.take_commands();
        // The sets fail, then a capture-pane with no marker and a select-layout
        // (sent outside the client) fail, then the real option answers.
        let replies = b"%begin 1 271 1\n%error unknown option\n%end 1 271 1\n\
            %begin 2 272 1\n%error unknown option\n%end 2 272 1\n\
            %begin 3 273 1\n%error unknown option\n%end 3 273 1\n\
            %begin 4 274 1\ncan't find pane: %9\n%error 4 274 1\n\
            %begin 5 275 1\nno such window: @9\n%error 5 275 1\n\
            %begin 6 276 1\nrune-option allow-passthrough\n%end 6 276 1\n\
            %begin 7 277 1\non\n%end 7 277 1\n\
            %begin 8 278 1\nrune-option focus-events\n%end 8 278 1\n\
            %begin 9 279 1\nunknown option\n%error 9 279 1\n";
        assert_eq!(
            client.feed(replies),
            vec![
                Update::Option {
                    name: "allow-passthrough".to_owned(),
                    value: Some("on".to_owned()),
                },
                Update::Option {
                    name: "focus-events".to_owned(),
                    value: None,
                },
            ]
        );
    }

    fn pane(id: u32, cols: u16, rows: u16) -> Layout {
        Layout::Pane { id, cols, rows }
    }

    /// tmux 3.4 attaching to a session with one window, as a pipe sees it.
    const ATTACH: &[u8] = b"%begin 1794750235 265 0\n%end 1794750235 265 0\n\
        %window-add @0\n%sessions-changed\n%session-changed $0 probe\n";

    fn attached() -> Client {
        let mut client = Client::default();
        assert_eq!(
            client.feed(ATTACH),
            vec![Update::Session("probe".to_owned())]
        );
        assert_eq!(
            client.take_commands(),
            format!("{LIST_WINDOWS}{LIST_WINDOWS}")
        );
        client
    }

    #[test]
    fn attaching_lists_the_windows_and_redraws_every_pane_once() {
        let mut client = attached();
        let windows = client.feed(
            b"%begin 1 274 1\nrune-window @0 0 1 %1 6b8b,100x30,0,0{50x30,0,0,0,49x30,51,0,1} vim a b\n\
              %end 1 274 1\n",
        );
        let first = Window {
            id: 0,
            index: 0,
            name: "vim a b".to_owned(),
            active: true,
            active_pane: 1,
            layout: Layout::Split {
                axis: Axis::Horizontal,
                cols: 100,
                rows: 30,
                children: vec![pane(0, 50, 30), pane(1, 49, 30)],
            },
        };
        assert_eq!(windows, vec![Update::Windows(vec![first.clone()])]);
        assert_eq!(
            client.take_commands(),
            format!("{}{}", capture(0), capture(1))
        );
        // The second listing the attach asked for redraws nothing.
        client.feed(
            b"%begin 1 275 1\nrune-window @0 0 1 %1 6b8b,100x30,0,0,0 vim a b\n%end 1 275 1\n",
        );
        assert_eq!(client.take_commands(), "");
    }

    #[test]
    fn a_capture_redraws_the_pane_under_its_cursor() {
        let mut client = attached();
        let updates = client.feed(
            b"%begin 1 272 1\nrune-capture %0 9 1\n%end 1 272 1\n\
              %begin 1 273 1\na\tb\n\x1b[1mc\n%end 1 273 1\n",
        );
        assert_eq!(
            updates,
            vec![Update::Output {
                pane: 0,
                bytes: b"\x1b[0m\x1b[H\x1b[Ja\tb\r\n\x1b[1mc\x1b[0m\x1b[2;10H".to_vec(),
            }]
        );
    }

    #[test]
    fn a_capture_keeps_trailing_cells_so_edge_backgrounds_survive() {
        // Without -N, capture-pane trims trailing spaces and a pane whose
        // right edge carries a background loses it on the redraw.
        assert!(capture(7).contains("capture-pane -p -e -N -t %7\n"), "{}", capture(7));
        let mut client = attached();
        let updates = client.feed(
            b"%begin 1 272 1\nrune-capture %0 0 0\n%end 1 272 1\n\
              %begin 1 273 1\n\x1b[41m  sidebar  \x1b[49m \n%end 1 273 1\n",
        );
        assert_eq!(
            updates,
            vec![Update::Output {
                pane: 0,
                bytes: b"\x1b[0m\x1b[H\x1b[J\x1b[41m  sidebar  \x1b[49m \x1b[0m\x1b[1;1H".to_vec(),
            }]
        );
    }

    #[test]
    fn a_capture_of_a_pane_that_is_gone_is_not_drawn() {
        let mut client = attached();
        let updates = client.feed(
            b"%begin 1 275 1\nrune-capture   \n%end 1 275 1\n\
              %begin 1 276 1\ncan't find pane: %9\n%error 1 276 1\n",
        );
        assert_eq!(updates, vec![]);
    }

    #[test]
    fn a_new_window_waits_for_its_listing_and_a_close_drops_it() {
        let mut client = attached();
        client.feed(b"%begin 1 274 1\nrune-window @0 0 1 %0 a87d,80x24,0,0,0 sh\n%end 1 274 1\n");
        client.take_commands();
        // No layout is reported for a new window, and a change to it waits
        // too: the notification names a window the cache lacks, so it waits
        // for the listing the window-add asks for, not a degraded push.
        assert_eq!(
            client.feed(b"%session-window-changed $0 @1\n%window-add @1\n%window-renamed @1 top\n"),
            vec![]
        );
        assert_eq!(client.take_commands(), LIST_WINDOWS);
        // Another session's window is not this one's to drop.
        assert_eq!(client.feed(b"%unlinked-window-close @7\n"), vec![]);
        let Some(Update::Windows(windows)) = client.feed(b"%unlinked-window-close @0\n").pop()
        else {
            panic!("a close is a new window list");
        };
        assert!(windows.is_empty());
    }

    #[test]
    fn a_named_key_is_left_for_the_multiplexer_to_encode() {
        assert_eq!(send_key(3, "S-Home"), "send-keys -t %3 S-Home\n");
    }

    #[test]
    fn input_is_hex_in_commands_of_at_most_256_bytes() {
        assert_eq!(send_keys(3, b"a;\n"), "send-keys -t %3 -H 61 3b 0a\n");
        let long = send_keys(0, &[b'x'; 300]);
        assert_eq!(long.lines().count(), 2);
        assert_eq!(long.lines().nth(1).unwrap().matches(" 78").count(), 44);
    }

    #[test]
    fn a_layout_that_resizes_a_pane_redraws_it_from_tmux() {
        let mut client = attached();
        client.feed(
            b"%begin 1 274 1\nrune-window @0 0 1 %1 6b8b,100x30,0,0{50x30,0,0,0,49x30,51,0,1} sh\n\
              %end 1 274 1\n",
        );
        client.take_commands();
        client.feed(b"%layout-change @0 6b8b,100x30,0,0{30x30,0,0,0,69x30,31,0,1} x *\n");
        assert_eq!(
            client.take_commands(),
            format!("{}{}", capture(0), capture(1))
        );
        // The same sizes again redraw nothing.
        client.feed(b"%layout-change @0 6b8b,100x30,0,0{30x30,0,0,0,69x30,31,0,1} x *\n");
        assert_eq!(client.take_commands(), "");
    }
}
