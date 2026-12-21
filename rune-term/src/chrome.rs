//! One tab strip. The panes are [`crate::chrome_view`]. The cell tree is [`crate::split`].

use std::hash::{DefaultHasher, Hash, Hasher};

use std::ops::Range;
use std::rc::Rc;

use rune::{col, el, icon, row, text, Color, Cx, Drag, El, Phase, PopupItem, PopupMenu, Tx};
use rune_kit::{
    popover, Button, ButtonVariant, Dialog, IconButton, IconButtonVariant, Kit, ListRow, Menu,
    Popover, TextInput, Toast, ToastRegion,
};

use crate::chrome_view;
use crate::model::{Model, Window};
use crate::tabs::{StripDrag, StripGesture};
use crate::theme::{self, Palette};

pub const PANE_MARK: u32 = 1;
pub const LEAF: LeafId = LeafId(1);

pub use crate::split::{Leaf, LeafId, Node};

/// The window titlebar height, and the strip that lives in it.
pub const TITLEBAR_H: f32 = 38.0;
/// The taller band a detailed tab needs for its subtitle.
pub const TITLEBAR_DETAILED_H: f32 = 54.0;
/// The band for group labels above a row of detailed tabs.
pub const TITLEBAR_GROUPED_H: f32 = 66.0;
/// The grouped band before a tab needs the taller row: the label row, a
/// compact tab row, and the same slack the tall band keeps.
pub const TITLEBAR_GROUPED_COMPACT_H: f32 = 52.0;
/// The label row above each group in the grouped style.
const GROUP_LABEL_H: f32 = 18.0;
/// A notice's width: wide enough for a shell command or a path, narrower
/// than the smallest useful window.
const NOTICE_WIDTH: f32 = 420.0;
/// The vertical tab list's width: a third wider than the popover's
/// 320 point default, so a title and its caption fit on one row.
const VERTICAL_TABS_W: f32 = 320.0 * 4.0 / 3.0;
/// Where the notice stack ends: clear of the window's bottom edge and of
/// the pane below the strip.
const NOTICE_BOTTOM: f32 = 48.0 + TITLEBAR_H;
/// A tab in the grouped style: two text rows inside a slightly taller band.
const GROUP_TAB_H: f32 = 42.0;

/// Whether the detailed tab band is in use: the setting allows it and a tab has a subtitle.
pub(crate) fn wants_detailed(model: &Model, id: crate::model::WindowId) -> bool {
    wants_detailed_in(model, model.window(id).expect("a window"))
}

/// [`wants_detailed`] against a window the caller already holds.
fn wants_detailed_in(model: &Model, window: &Window) -> bool {
    matches!(
        model.config.settings.tab_style,
        crate::settings::TabStyle::Detailed | crate::settings::TabStyle::Grouped
    ) && window.tabs.iter().any(|tab| {
        tab.status
            .as_ref()
            .is_some_and(|status| !status.subtitle.is_empty())
    })
}

/// Whether the group layout is in use.
pub(crate) fn wants_grouped(model: &Model) -> bool {
    model.config.settings.tab_style == crate::settings::TabStyle::Grouped
}

/// A tab row's height in the grouped strip: the tall two-line row when a
/// tab has a subtitle, the compact one otherwise. A collapsed group shows
/// its label and the selected tab, so it needs no extra height.
fn group_tab_h(model: &Model, id: crate::model::WindowId) -> f32 {
    group_tab_h_in(model, model.window(id).expect("a window"))
}

/// [`group_tab_h`] against a window the caller already holds.
fn group_tab_h_in(model: &Model, window: &Window) -> f32 {
    if wants_detailed_in(model, window) {
        GROUP_TAB_H
    } else {
        tab_box_height(TITLEBAR_H)
    }
}

/// The titleband height for the terminal window. The grouped style keeps its
/// label row always; its tab row grows when a tab needs the taller one.
pub(crate) fn titlebar_height(model: &Model, id: crate::model::WindowId) -> f32 {
    if wants_grouped(model) {
        if group_tab_h(model, id) == GROUP_TAB_H {
            TITLEBAR_GROUPED_H
        } else {
            TITLEBAR_GROUPED_COMPACT_H
        }
    } else if wants_detailed(model, id) {
        TITLEBAR_DETAILED_H
    } else {
        TITLEBAR_H
    }
}

/// The fewest characters of text a tab always fits.
const TAB_MIN_CHARS: f32 = 9.0;
/// The narrowest tab: nine characters of text, a close button and padding.
const TAB_MIN: f32 = TAB_OVERHEAD + TAB_MIN_CHARS * TAB_CHAR_W;
/// Room a tab needs around its text: padding, the close button, a status dot.
const TAB_OVERHEAD: f32 = 58.0;
const TAB_CHAR_W: f32 = 7.4;
/// The width a collapsed group takes: enough for a few short titles.
const COLLAPSED_TAB_W: f32 = TAB_MIN * 1.5;
/// Between the strip's items.
const STRIP_GAP: f32 = 3.0;
/// Travel before a press on the strip becomes a drag; less is a click.
const DRAG_START: f32 = 4.0;
pub(crate) const TAB_PAD_X: f32 = 14.0;
pub(crate) const TAB_RADIUS: f32 = 7.0;

/// The title band's height: the window's own when it has one, else [`TITLEBAR_H`].
pub(crate) fn band_height(insets_height: f32) -> f32 {
    if insets_height > 0.0 {
        insets_height
    } else {
        TITLEBAR_H
    }
}

/// A tab's height inside a band of `band` points.
pub(crate) fn tab_box_height(band: f32) -> f32 {
    (band - 10.0).max(22.0)
}

/// The band across the top of a window. Native controls sit over `leading` and
/// `trailing`, and the empty part of the band drags the window.
pub(crate) fn title_strip(band: f32, leading: f32, trailing: f32, fill: Color) -> El {
    row()
        .w_full()
        .h(band)
        .fill(fill)
        .center_y()
        .pl(leading + 10.0)
        .pr(trailing + 10.0)
        .gap(STRIP_GAP)
        .window_drag()
}

/// A strip's trailing caret and `+` buttons, with the caret's vertical tab
/// panel when it is open. The popover owns the caret, so the anchor is the
/// button itself; its floating layer goes to `layer`, which the caller mounts.
fn strip_actions(
    model: &Model,
    window: crate::model::WindowId,
    tab_h: f32,
    p: &Palette,
    layer: &mut Vec<El>,
) -> El {
    let caret = vertical_tabs_button(model, tab_h, window, p);
    let plus = new_tab_button(tab_h, window, p);
    if !model.window(window).is_some_and(|w| w.vertical_tabs_open) {
        return row().gap(STRIP_GAP).child(caret).child(plus);
    }
    let k = crate::settings_ui::kit(p);
    let search = TextInput::new(&model.window(window).expect("a window").tab_search)
        .placeholder("Search tabs")
        .width(None)
        .on_edit(move |model: &mut Model| &mut model.window_mut(window).expect("a window").tab_search)
        .build(&k)
        .key("vertical-tabs-search");
    // The list takes what the field leaves: the column shrinks inside the
    // popover's fitted surface, so the scroll area never runs under the field.
    let panel = col()
        .w_full()
        .gap(8.0)
        .shrink()
        .min_h(0.0)
        .child(search)
        .child(popover::fit_scroll(vertical_tabs(model, window, p)));
    let anchor = Popover::new("vertical-tabs")
        .trigger(caret)
        .width(VERTICAL_TABS_W)
        .padding(12.0)
        .placement(rune_kit::Placement::BottomEnd)
        .open(true)
        .on_close(move |model: &mut Model| {
            model.set_vertical_tabs(window, false);
            if let Some(w) = model.window_mut(window) {
                w.tab_search = rune::TextEdit::new("");
            }
        })
        .child(panel)
        .build(&crate::settings_ui::kit(p), layer);
    row().gap(STRIP_GAP).child(anchor).child(plus)
}

/// The strip's scrolling tab row, keyed `tabs` (what `tab_widths` measures
/// and `reveal` scrolls). The caller puts the caret and `+` after it, so a
/// long strip scrolls under them rather than past them.
fn tab_row(strip: El) -> El {
    row()
        .key("tabs")
        .grow(1.0)
        .min_w(0.0)
        .scroll_x()
        .child(strip)
}

/// Tab strip. Dark chrome above the black pane.
pub fn tab(p: &Palette) -> rune::Color {
    theme::linear(p.tab_bg)
}

/// Cell background. Transparent cells show this.
pub fn slot(p: &Palette) -> rune::Color {
    theme::linear(p.bg)
}

pub fn text_color(p: &Palette) -> rune::Color {
    theme::linear(p.fg)
}

pub fn slot_premul(bg: u32, srgb_blend: bool) -> [f32; 4] {
    let slot = theme::linear(bg);
    if srgb_blend {
        slot.premul_srgb(1.0)
    } else {
        slot.premul(1.0)
    }
}

/// Identifies a group of tabs (e.g. one attached tmux session).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TabGroupId(pub u32);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabGroup {
    pub id: TabGroupId,
    pub label: String,
    /// Only the label shows, and the group's selected tab.
    pub collapsed: bool,
    /// Its link dropped: the tabs keep what they last showed until it reconnects.
    pub lost: bool,
}

/// What a program reported for a tab's status line, ready for the strip to draw.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct TabStatus {
    /// The program's own name for the session, from OSC 7501's `title`.
    /// Shown in place of the tab's title while it is set.
    pub title: String,
    /// Short text under the tab's title.
    pub subtitle: String,
    /// Icon or label for the activity indicator.
    pub indicator: String,
    /// Colour of the indicator, when the program named one.
    pub color: Option<u32>,
    /// Longer text kept for a tooltip or a status list.
    pub detail: String,
}

impl TabStatus {
    /// How pressing the status is, for the summary a tab shows across its
    /// panes: blocked first, then error, done, working and idle.
    pub(crate) fn rank(&self) -> u8 {
        match self.indicator.as_str() {
            "blocked" => 4,
            "error" => 3,
            "done" => 2,
            "working" => 1,
            _ => 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tab {
    pub title: String,
    pub profile: String,
    pub root: Node,
    pub focused: LeafId,
    /// Group this tab belongs to, if any.
    pub group: Option<TabGroupId>,
    /// The multiplexer window this tab shows. Its group's backend owns the layout.
    pub window: Option<u32>,
    /// The multiplexer window's name, when `window` is set: what tmux calls it.
    /// A caption falls back to it; the program's own titles come first.
    pub window_name: Option<String>,
    /// The tree a window resize scales, and the tree it made last. A root that
    /// is not the one it made was split or dragged since, and is the new basis.
    pub fit: Option<(Node, Node)>,
    /// The last status this tab's shell reported, if any.
    pub status: Option<TabStatus>,
    /// The pane whose title and status the strip shows: most recently used.
    pub mru: Option<term_vt::SurfaceId>,
}

/// What a failed attempt to open a remote used, so the notice can try again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Retry {
    /// The multiplexer, its host and its server.
    pub target: crate::mux::Target,
    /// The arguments the attempt ran the multiplexer with.
    pub args: Vec<String>,
    /// The profile the group would take, when a profile opened it.
    pub profile: Option<String>,
    /// How the host was reached.
    pub transport: crate::settings::Transport,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub title: String,
    pub detail: String,
    /// The pane this came from, so clicking the toast can reveal it.
    pub source: Option<term_vt::SurfaceId>,
    /// The multiplexer group a reconnect act would bring back.
    pub group: Option<TabGroupId>,
    /// How to open the remote again, for a notice that reports a failed try.
    pub retry: Option<Retry>,
}

pub fn view(model: &Model, cx: &mut Cx<Model>) -> El {
    let window = model.view_window(cx);
    cx.titlebar_height(titlebar_height(model, window));
    let p = model.palette.as_ref();
    let mut overlay = Vec::new();
    let tab = tab_strip(model, window, cx, &mut overlay);
    let pane = chrome_view::area(model, window, cx);
    // Rune delivers Cmd+V to the root handler, not to the focused pane.
    let mut root = col()
        .key("rune-term-root")
        .w_full()
        .h_full()
        .fill(theme::linear(p.tab_bg))
        .on_paste_content(crate::selection::on_paste_content)
        .child(tab)
        .child(pane);
    let win = model.window(window);
    if let Some(uri) = win.and_then(|w| w.pending_link_open.as_ref()) {
        root = root.child(confirm_open_link(uri, window, p));
    }
    if let Some(prompt) = win.and_then(|w| w.name_prompt.as_ref()) {
        let mut layer = Vec::new();
        name_prompt(prompt, window, &crate::settings_ui::kit(p), &mut layer);
        root = root.children(layer);
    }
    if let Some(popup) = win.and_then(|w| w.popup.as_ref()) {
        let mut layer = Vec::new();
        popup_menu(popup, window, &crate::settings_ui::kit(p), &mut layer);
        root = root.children(layer);
    }
    if let Some(crate::closing::PendingClose::Confirm {
        window: at,
        close,
        running,
    }) = win.and_then(|w| w.closing.as_ref())
    {
        let mut layer = Vec::new();
        confirm_close(
            *close,
            running,
            *at,
            &crate::settings_ui::kit(p),
            &mut layer,
        );
        root = root.children(layer);
    }
    if let Some((_, text)) = win.and_then(|w| w.pending_paste.as_ref()) {
        let mut layer = Vec::new();
        confirm_paste(text, window, &crate::settings_ui::kit(p), &mut layer);
        root = root.children(layer);
    }
    root = root.children(overlay);
    let notices = win.map(|w| w.notices.clone()).unwrap_or_default();
    if !notices.is_empty() {
        let k = crate::settings_ui::kit(p);
        let mut region = ToastRegion::new().pin(None, None, Some(32.0), Some(NOTICE_BOTTOM));
        for (i, notice) in notices.iter().enumerate() {
            // The title truncates to one line, so a long notice (a shell
            // command, an error) loses its text there. Wrapped, and with the
            // body only when there is one, it reads whole.
            let base = Toast::new(format!("notice-{i}"), notice.title.as_str())
                .wrap_title(true)
                .width(NOTICE_WIDTH)
                .on_close(move |model: &mut Model| {
                    if let Some(w) = model.window_mut(window) {
                        w.notices.remove(i);
                    }
                });
            let base = if notice.detail.trim().is_empty() {
                base
            } else {
                base.description(notice.detail.as_str())
            };
            let toast = match (notice.group, notice.retry.clone()) {
                (Some(group), _) => base.action(
                    &k,
                    "Reconnect",
                    true,
                    move |model: &mut Model, _: &mut rune::Tx| {
                        crate::mux::reconnect_group(model, group);
                    },
                ),
                (None, Some(retry)) => base.action(
                    &k,
                    "Try again",
                    true,
                    move |model: &mut Model, _: &mut rune::Tx| {
                        if let Some(w) = model.window_mut(window) {
                            w.notices.remove(i);
                        }
                        crate::mux::retry(model, window, &retry);
                    },
                ),
                (None, None) => base,
            }
            .build(&k);
            let toast = if let Some(surface) = notice.source {
                toast.on_press(move |model: &mut Model, tx: &mut rune::Tx| {
                    if crate::tabs::focus_surface(model, surface, tx) {
                        if let Some(w) = model.window_mut(window) {
                            w.notices.remove(i);
                        }
                    }
                })
            } else {
                toast
            };
            region = region.toast(toast);
        }
        root = root.child(region.build(&k));
    }
    // Each window's view records its own size; the id is the view's key,
    // which is the window's id by construction (`window-N`).
    if let Some(size) = cx.layout_size("rune-term-root") {
        let id = crate::model::window_id(cx.window_key()).unwrap_or(0);
        model.shared.note_window_size(id, size);
    }
    root
}

/// A platform with no native pop-up menus hands the request here: draw it in the window.
fn popup_menu(request: &rune::PopupMenuRequest, window: crate::model::WindowId, k: &Kit, layer: &mut Vec<El>) {
    Menu::from_popup_menu("popup-menu", request, move |model: &mut Model, picked, tx| {
        if let Some(w) = model.window_mut(window) {
            w.popup = None;
        }
        tx.resolve_popup_menu(picked);
    })
    .build_overlay(k, layer);
}

/// Return or the submit button takes the name; Escape, Cancel or a click outside drops it.
fn name_prompt(prompt: &crate::mux::NamePrompt, window: crate::model::WindowId, k: &Kit, layer: &mut Vec<El>) {
    use crate::mux::Naming;
    let (title, field_label, submit, description) = match &prompt.naming {
        Naming::Session(target) => (
            format!("New {} session", target.program.name()),
            "Session name",
            "Create",
            "An existing session is attached, a new one is created.".to_owned(),
        ),
        Naming::Host(program) => (
            format!("New {} session on a host", program.name()),
            "Host",
            "Connect",
            "A host name, user@host, or an ~/.ssh/config alias.".to_owned(),
        ),
        Naming::Profile(_) => (
            "Save as profile".to_owned(),
            "Profile name",
            "Save",
            "Reopens this session from the pane menu or --profile.".to_owned(),
        ),
    };
    let description = prompt.error.clone().unwrap_or(description);
    let field = TextInput::new(&prompt.edit)
        .placeholder(field_label)
        .label(field_label)
        .width(None)
        .on_edit(move |model: &mut Model| {
            &mut model
                .window_mut(window)
                .and_then(|w| w.name_prompt.as_mut())
                .expect("the prompt is open")
                .edit
        })
        .on_submit(move |model: &mut Model, _tx| crate::mux::submit_name(model, window))
        .build(k)
        .key("session-name")
        .autofocus();
    let buttons = row()
        .w_full()
        .gap(8.0)
        .justify_end()
        .child(
            Button::new("Cancel")
                .on_press(move |model: &mut Model| {
                    if let Some(w) = model.window_mut(window) {
                        w.name_prompt = None;
                    }
                })
                .build(k)
                .key("cancel-name-session"),
        )
        .child(
            Button::new(submit)
                .variant(ButtonVariant::Submit)
                .on_press(move |model: &mut Model| crate::mux::submit_name(model, window))
                .build(k)
                .key("create-session"),
        );
    Dialog::new("name-session", title)
        .description(description)
        .width(360.0)
        .fit()
        .open(true)
        .on_close(move |model: &mut Model| {
            if let Some(w) = model.window_mut(window) {
                w.name_prompt = None;
            }
        })
        .child(
            col()
                .w_full()
                .gap(16.0)
                .pl(16.0)
                .pr(16.0)
                .pb(16.0)
                .child(field)
                .child(buttons),
        )
        .build(k, layer);
}

/// Close ends what runs; Cancel, Escape or a click outside keeps it.
fn confirm_close(
    close: crate::closing::Close,
    running: &[String],
    window: crate::model::WindowId,
    k: &Kit,
    layer: &mut Vec<El>,
) {
    use crate::closing::Close;
    let title = match close {
        Close::Pane(_) | Close::SessionPane { .. } => "Close this pane?",
        Close::Tab(_) | Close::Hide { .. } => "Close this tab?",
        Close::SessionWindow { .. } => "Close this window?",
    };
    let names = running.join(", ");
    let verb = if running.len() == 1 { "is" } else { "are" };
    let buttons = row()
        .w_full()
        .gap(8.0)
        .justify_end()
        .child(
            Button::new("Cancel")
                .on_press(move |model: &mut Model| {
                    if let Some(w) = model.window_mut(window) {
                        w.closing = None;
                    }
                })
                .build(k)
                .key("cancel-close"),
        )
        .child(
            Button::new("Close")
                .variant(ButtonVariant::Danger)
                .on_press(move |model: &mut Model, tx: &mut Tx| {
                    crate::closing::confirm(model, window, tx)
                })
                .build(k)
                .key("confirm-close"),
        );
    Dialog::new("confirm-close-dialog", title)
        .description(format!("{names} {verb} still running in it."))
        .width(360.0)
        .fit()
        .open(true)
        .on_close(move |model: &mut Model| {
            if let Some(w) = model.window_mut(window) {
                w.closing = None;
            }
        })
        .child(col().w_full().pl(16.0).pr(16.0).pb(16.0).child(buttons))
        .build(k, layer);
}

/// Paste asks before text that could run as Enter or close a bracket.
fn confirm_paste(text: &str, window: crate::model::WindowId, k: &Kit, layer: &mut Vec<El>) {
    let reason = if text.contains(['\r', '\n']) {
        "It contains line breaks. The program may read them as Enter."
    } else {
        "It contains the end of a bracketed paste."
    };
    let preview: String = text.chars().take(60).collect();
    let buttons = row()
        .w_full()
        .gap(8.0)
        .justify_end()
        .child(
            Button::new("Cancel")
                .on_press(move |model: &mut Model| {
                    if let Some(w) = model.window_mut(window) {
                        w.pending_paste = None;
                    }
                })
                .build(k)
                .key("cancel-paste"),
        )
        .child(
            Button::new("Paste")
                .variant(ButtonVariant::Danger)
                .on_press(crate::selection::confirm_paste)
                .build(k)
                .key("confirm-paste"),
        );
    Dialog::new("confirm-paste-dialog", "Paste this text?")
        .description(format!("{reason}\n\n{preview}"))
        .width(360.0)
        .fit()
        .open(true)
        .on_close(move |model: &mut Model| {
            if let Some(w) = model.window_mut(window) {
                w.pending_paste = None;
            }
        })
        .child(col().w_full().pl(16.0).pr(16.0).pb(16.0).child(buttons))
        .build(k, layer);
}

fn confirm_open_link(uri: &str, window: crate::model::WindowId, p: &Palette) -> El {
    let shown = if uri.len() > 80 {
        format!("{}…", &uri[..uri.floor_char_boundary(79)])
    } else {
        uri.to_string()
    };
    let to_open = uri.to_string();
    let card = col()
        .key("confirm-open-link")
        .w(420.0)
        .fill(theme::linear(p.tab_bg))
        .border(1.0, theme::linear(p.active_border))
        .radius(8.0)
        .gap(12.0)
        .pl(16.0)
        .pr(16.0)
        .pt(14.0)
        .pb(14.0)
        .modal(true, move |model: &mut Model| {
            if let Some(w) = model.window_mut(window) {
                w.pending_link_open = None;
            }
        })
        .child(text("Open external link?").color(text_color(p)))
        .child(text(shown).color(theme::linear(p.muted)))
        .child(
            row()
                .w_full()
                .gap(8.0)
                .justify_center()
                .child(
                    el().key("cancel-open-link")
                        .pl(12.0)
                        .pr(12.0)
                        .pt(6.0)
                        .pb(6.0)
                        .radius(6.0)
                        .border(1.0, theme::linear(p.active_border))
                        .focusable(true)
                        .on_press(move |model: &mut Model, _tx: &mut rune::Tx| {
                            if let Some(w) = model.window_mut(window) {
                                w.pending_link_open = None;
                            }
                        })
                        .child(text("Cancel").color(theme::linear(p.muted))),
                )
                .child(
                    el().key("open-link")
                        .pl(12.0)
                        .pr(12.0)
                        .pt(6.0)
                        .pb(6.0)
                        .radius(6.0)
                        .fill(theme::linear(p.accent))
                        .focusable(true)
                        .on_press(move |model: &mut Model, _tx: &mut rune::Tx| {
                            crate::hyperlink::open_confirmed(&to_open);
                            if let Some(w) = model.window_mut(window) {
                                w.pending_link_open = None;
                            }
                        })
                        .child(text("Open").color(text_color(p))),
                ),
        );
    rune::el()
        .key("confirm-open-link-overlay")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .center()
        .child(card)
}

fn tab_strip(
    model: &Model,
    window: crate::model::WindowId,
    cx: &mut Cx<Model>,
    overlay: &mut Vec<El>,
) -> El {
    if wants_grouped(model) {
        return grouped_tab_strip(model, window, cx, overlay);
    }
    let p = model.palette.as_ref();
    let insets = cx.chrome_insets();
    let h = band_height(insets.height);
    let leading = insets.leading.max(cx.titlebar_inset());
    let tab_h = tab_box_height(h);
    let bar = title_strip(h, leading, insets.trailing, theme::linear(p.tab_bg));
    // One gap between every strip child, the same the width budget counts.
    let mut strip = row().gap(STRIP_GAP);
    let held = model.window(window).expect("a window");
    let active = held.active;
    let tabs = &held.tabs;
    let groups = &held.tab_groups;
    if tabs.is_empty() {
        return bar.child(strip_actions(model, window, tab_h, p, overlay));
    }
    let blocks = crate::tabs::blocks(tabs);
    // A collapsed group's hidden tabs take no share of the bar; only the
    // active tab of the group shows.
    let is_hidden = |index: usize| {
        tabs[index]
            .group
            .and_then(|id| groups.iter().find(|group| group.id == id))
            .is_some_and(|group| group.collapsed)
            && index != active
    };
    let order: Vec<usize> = blocks
        .iter()
        .flat_map(|block| block.clone())
        .filter(|&index| !is_hidden(index))
        .collect();
    let widths_in_order = tab_widths(model, held, cx, &order, 0.0);
    let mut by_index = vec![TAB_MIN; tabs.len()];
    for (slot, &index) in order.iter().enumerate() {
        by_index[index] = widths_in_order[slot];
    }
    let pitches: Vec<f32> = by_index.into_iter().map(|w| w + STRIP_GAP).collect();
    let widths: Rc<[f32]> = blocks
        .iter()
        .map(|block| block_width(held, block, &pitches[block.clone()], cx))
        .collect();
    let known: Vec<(Option<crate::chrome::TabGroupId>, Tab)> =
        tabs.iter().map(|tab| (tab.group, tab.clone())).collect();
    let group_ids: Vec<(crate::chrome::TabGroupId, TabGroup)> = groups
        .iter()
        .map(|group| (group.id, group.clone()))
        .collect();
    let group_at = |id: crate::chrome::TabGroupId| {
        group_ids
            .iter()
            .find(|(known, _)| *known == id)
            .map(|(_, group)| group)
    };
    let drag = model.window(window).and_then(|w| w.strip.drag());
    let moved = drag
        .filter(|drag| drag.group.is_none())
        .and_then(|drag| widths.get(drag.from))
        .copied()
        .unwrap_or(0.0);
    for (block_at, block) in blocks.iter().enumerate() {
        let index = block.start;
        let tab_group = known[index].0;
        let group = tab_group.and_then(group_at);
        let group_ref = group.as_ref();
        let block_dx = slide(drag, None, block_at, moved);
        let block_dragged = dragged(drag, None, block_at);
        let lane = Rc::clone(&widths);
        let on_block = move |model: &mut Model, drag: &mut Drag, tx: &mut Tx| {
            drag_strip(model, window, None, block_at, &lane, drag, tx);
        };
        if let Some(group) = group_ref {
            let label = group_label(model, window, group, block.len(), tab_h, false, true, true, p)
                .on_drag(on_block.clone());
            strip = strip.child(follow(label, block_dx, block_dragged));
        }
        let inside: Rc<[f32]> = pitches[block.clone()].to_vec().into();
        for index in block.clone() {
            let is_active = index == active;
            if group_ref.is_some_and(|group| group.collapsed) && !is_active {
                continue;
            }
            let at_in = index - block.start;
            let pitch = pitches[index];
            let tab = tab_in(model, window, index, tab_h, p, pitch - STRIP_GAP);
            let tab = match tab_group {
                // A collapsed group shows one tab, which has nowhere to go.
                Some(id) if group_ref.is_some_and(|group| group.collapsed) => {
                    let tab =
                        tab.on_drag(move |model: &mut Model, drag: &mut Drag, tx: &mut Tx| {
                            drag_strip(model, window, Some(id), 0, &[pitch], drag, tx);
                        });
                    follow(tab, block_dx, block_dragged)
                }
                Some(id) => {
                    let lane = Rc::clone(&inside);
                    let dx = block_dx + slide(drag, Some(id), at_in, pitch);
                    let held = block_dragged || dragged(drag, Some(id), at_in);
                    let tab =
                        tab.on_drag(move |model: &mut Model, drag: &mut Drag, tx: &mut Tx| {
                            drag_strip(model, window, Some(id), at_in, &lane, drag, tx);
                        });
                    follow(tab, dx, held)
                }
                None => follow(tab.on_drag(on_block.clone()), block_dx, block_dragged),
            };
            strip = strip.child(tab);
        }
    }
    bar.child(tab_row(strip))
        .child(strip_actions(model, window, tab_h, p, overlay))
}

/// Group names on their own row above a full-width row of tabs.
fn grouped_tab_strip(
    model: &Model,
    at: crate::model::WindowId,
    cx: &mut Cx<Model>,
    overlay: &mut Vec<El>,
) -> El {
    let p = model.palette.as_ref();
    let insets = cx.chrome_insets();
    let leading = insets.leading.max(cx.titlebar_inset());
    let h = band_height(insets.height);
    let bar = title_strip(h, leading, insets.trailing, theme::linear(p.tab_bg));
    // One gap between every block, the same the width budget counts.
    let mut strip = row().gap(STRIP_GAP);
    let window = model.window(at).expect("a window");
    let tab_h = group_tab_h_in(model, window);
    let active = window.active;
    let tabs = &window.tabs;
    let groups = &window.tab_groups;
    let count = tabs.len();
    if count == 0 {
        return bar.child(strip_actions(model, at, tab_h, p, overlay));
    }
    let group_of = |id: crate::chrome::TabGroupId| groups.iter().find(|group| group.id == id);
    let blocks = crate::tabs::blocks(tabs);
    // A collapsed group's tabs fold into its card, so they take no share of
    // the bar; what remains is theirs to take when the group expands.
    let is_folded = |index: usize| {
        tabs[index]
            .group
            .and_then(group_of)
            .is_some_and(|group| group.collapsed)
    };
    let reserved: f32 = blocks
        .iter()
        .filter(|block| is_folded(block.start))
        .map(|block| collapsed_block_w(cx, tabs[block.start].group.and_then(group_of)) + STRIP_GAP)
        .sum();
    let order: Vec<usize> = blocks
        .iter()
        .flat_map(|block| block.clone())
        .filter(|&index| !is_folded(index))
        .collect();
    let tab_widths = tab_widths(model, window, cx, &order, reserved);
    let mut by_index = vec![TAB_MIN; count];
    for (slot, &index) in order.iter().enumerate() {
        by_index[index] = tab_widths[slot];
    }
    let pitches: Vec<f32> = by_index.into_iter().map(|w| w + STRIP_GAP).collect();
    let block_widths: Rc<[f32]> = blocks
        .iter()
        .map(|block| {
            let collapsed = tabs[block.start]
                .group
                .and_then(group_of)
                .is_some_and(|group| group.collapsed);
            if collapsed {
                collapsed_block_w(cx, tabs[block.start].group.and_then(group_of))
            } else {
                pitches[block.clone()].iter().sum()
            }
        })
        .collect();
    let drag = model.window(at).and_then(|w| w.strip.drag());
    let moved = drag
        .filter(|drag| drag.group.is_none())
        .and_then(|drag| block_widths.get(drag.from))
        .copied()
        .unwrap_or(0.0);
    for (block_at, block) in blocks.iter().enumerate() {
        let index = block.start;
        let tab_group = tabs[index].group;
        let group_ref = tab_group.and_then(group_of);
        let dx = slide(drag, None, block_at, moved);
        let held = dragged(drag, None, block_at);
        let lane = Rc::clone(&block_widths);
        let on_block = move |model: &mut Model, drag: &mut Drag, tx: &mut Tx| {
            drag_strip(model, at, None, block_at, &lane, drag, tx);
        };
        let collapsed = group_ref.is_some_and(|group| group.collapsed);
        let group_w: f32 = if collapsed {
            collapsed_block_w(cx, group_ref)
        } else {
            pitches[block.clone()].iter().sum::<f32>() - STRIP_GAP
        };

        let top = row().h(GROUP_LABEL_H).w(group_w).child(match group_ref {
            Some(group) => group_label(
                model,
                at,
                group,
                block.len(),
                GROUP_LABEL_H,
                true,
                false,
                collapsed,
                p,
            )
            .on_drag(on_block.clone()),
            None => row().h(GROUP_LABEL_H).grow(1.0).center_y().child(
                row()
                    .pl(10.0)
                    .pr(10.0)
                    .max_w(group_w)
                    .on_drag(on_block.clone())
                    .child(
                        text(thin_caption(model, tabs[index].clone()))
                            .key(format!("thin-caption-{index}"))
                            .font(crate::settings_ui::kit(p).ty.caption())
                            .color(theme::linear(p.muted))
                            .truncate(),
                    ),
            ),
        });
        let mut row_el = row().h(tab_h).w(group_w).gap(STRIP_GAP);
        if collapsed {
            let group = group_ref
                .cloned()
                .expect("a collapsed block belongs to a group");
            let hue = group_color(&group, p);
            let id = group.id;
            let mut border = hue;
            border.a = 0.5;
            let tabs: Vec<usize> = block.clone().collect();
            // The card speaks for the tab a press on it would reveal.
            let speaks = tabs
                .iter()
                .find(|&&i| i == active)
                .or_else(|| tabs.first())
                .copied();
            let caption = speaks
                .map(|i| caption_in(window, model, i))
                .unwrap_or_default();
            let caption_color = if tabs.contains(&active) {
                text_color(p)
            } else {
                theme::linear(p.muted)
            };
            let dots = group_dots(at, active, &group, &tabs, p);
            row_el = row_el.child(
                row()
                    .key(format!("tab-group-collapsed-{}", group.label))
                    .h(tab_h)
                    .grow(1.0)
                    .min_w(0.0)
                    .pl(TAB_PAD_X)
                    .pr(4.0)
                    .gap(6.0)
                    .center_y()
                    .radius(TAB_RADIUS)
                    .fill(wash(hue))
                    .border(1.0, border)
                    .preserve_focus_on_press(true)
                    .on_drag(on_block.clone())
                    .on_press(move |model: &mut Model, tx: &mut Tx| {
                        if take_drop(model, at, tx) {
                            return;
                        }
                        if let Some(group) = model.window_mut(at).and_then(|window| {
                            window.tab_groups.iter_mut().find(|group| group.id == id)
                        }) {
                            group.collapsed = false;
                        }
                        crate::tabs::focus_active(model, at, tx);
                    })
                    .child(
                        dots.key(format!("tab-dots-collapsed-{}", group.label))
                            .center_y(),
                    )
                    .child(
                        text(caption)
                            .key(format!("tab-group-collapsed-caption-{}", group.label))
                            .font(crate::settings_ui::kit(p).ty.caption())
                            .grow(1.0)
                            .min_w(0.0)
                            .color(caption_color)
                            .truncate(),
                    )
                    .child(
                        row()
                            .key(format!("tab-group-detach-{}", group.label))
                            .w(20.0)
                            .h(20.0)
                            .center()
                            .radius(TAB_RADIUS)
                            .hover(hover_overlay(p))
                            .preserve_focus_on_press(true)
                            .on_press(move |model: &mut Model, tx: &mut Tx| {
                                if take_drop(model, at, tx) {
                                    return;
                                }
                                let index = model.window(at).and_then(|window| {
                                    window.tabs.iter().position(|tab| tab.group == Some(id))
                                });
                                if let Some(index) = index {
                                    crate::mux::detach(model, at, index, tx);
                                }
                            })
                            .child(text("×").color(theme::linear(p.muted))),
                    ),
            );
        } else {
            let inside: Rc<[f32]> = pitches[block.clone()].to_vec().into();
            for index in block.clone() {
                let at_in = index - block.start;
                let pitch = pitches[index];
                let tab = tab_el(model, window, at, index, tab_h, p, pitch - STRIP_GAP);
                let tab = match tab_group {
                    Some(id) => {
                        let lane = Rc::clone(&inside);
                        let inner_dx = slide(drag, Some(id), at_in, pitch);
                        let inner_held = dragged(drag, Some(id), at_in);
                        follow(
                            tab.on_drag(move |model: &mut Model, drag: &mut Drag, tx: &mut Tx| {
                                drag_strip(model, at, Some(id), at_in, &lane, drag, tx);
                            }),
                            inner_dx,
                            inner_held,
                        )
                    }
                    None => tab.on_drag(on_block.clone()),
                };
                row_el = row_el.child(tab);
            }
        }
        let frame = col()
            .key(match group_ref {
                Some(group) => format!("tab-group-frame-{}", group.label),
                None => format!("tab-group-frame-{index}"),
            })
            .w(group_w)
            .child(top)
            .child(row_el);
        strip = strip.child(follow(frame, dx, held));
    }
    bar.child(tab_row(strip)).child(
        col()
            .child(el().h(GROUP_LABEL_H))
            .child(strip_actions(model, at, tab_h + 8.0, p, overlay)),
    )
}

/// [`tab_el`] for a caller that does not hold the window.
fn tab_in(
    model: &Model,
    id: crate::model::WindowId,
    index: usize,
    tab_h: f32,
    p: &Palette,
    tab_w: f32,
) -> El {
    let window = model.window(id).expect("a window");
    tab_el(model, window, id, index, tab_h, p, tab_w)
}

fn tab_el(
    model: &Model,
    window: &Window,
    at: crate::model::WindowId,
    index: usize,
    tab_h: f32,
    p: &Palette,
    tab_w: f32,
) -> El {
    let active = index == window.active;
    let tab_group = window.tabs[index].group;
    let hue = tab_group
        .and_then(|id| window.tab_groups.iter().find(|group| group.id == id))
        .map(|group| group_color(group, p));
    let color = if active {
        text_color(p)
    } else {
        theme::linear(p.muted)
    };
    let mut tab = row()
        .key(format!("tab-{index}"))
        .h(tab_h)
        .w(tab_w)
        .pl(TAB_PAD_X)
        .pr(4.0)
        .gap(6.0)
        .center_y()
        .radius(TAB_RADIUS)
        .preserve_focus_on_press(true)
        .on_press(move |model: &mut Model, tx: &mut Tx| {
            if take_drop(model, at, tx) {
                return;
            }
            if crate::tabs::select(model, at, index) {
                crate::tabs::focus_active(model, at, tx);
            } else {
                tx.live_only();
            }
        })
        .on_secondary_press_local(move |model: &mut Model, point, tx| {
            tab_menu(model, at, index, point.window(), tx);
        });
    if active {
        tab = tab.fill(theme::linear(p.bg)).border(
            1.0,
            if let Some(hue) = hue {
                hue
            } else {
                theme::linear(p.active_border)
            },
        );
    } else if let Some(hue) = hue {
        let mut border = hue;
        border.a = 0.5;
        tab = tab.border(1.0, border);
    } else {
        // Quieter than the frame on the focused tab, in every theme.
        let mut border = theme::linear(p.active_border);
        border.a = 0.5;
        tab = tab.border(1.0, border);
    }
    let caption = caption_in(window, model, index);
    let mut title = text(caption.clone())
        .key(format!("tab-label-{index}"))
        .min_w(0.0)
        .color(color)
        .truncate()
        .help(caption);
    if let Some(status) = window.tabs[index].status.as_ref() {
        if !status.subtitle.is_empty() {
            title = title.help_row(status.subtitle.clone());
        }
        if !status.detail.is_empty() {
            title = title.help_row(status.detail.clone());
        }
    }
    let mut lines = col()
        .key(format!("tab-lines-{index}"))
        .grow(1.0)
        .min_w(0.0)
        .gap(1.0)
        .child(title);
    if matches!(
        model.config.settings.tab_style,
        crate::settings::TabStyle::Detailed | crate::settings::TabStyle::Grouped
    ) {
        if let Some(status) = window.tabs[index]
            .status
            .as_ref()
            .filter(|status| !status.subtitle.is_empty())
        {
            let subtitle = status.subtitle.clone();
            let line = text(subtitle.clone())
                .key(format!("tab-subtitle-{index}"))
                .font(crate::settings_ui::kit(p).ty.caption())
                .min_w(0.0)
                .color(theme::linear(p.muted))
                .truncate();
            lines = lines.child(if status.detail.is_empty() {
                line.help_when_truncated(subtitle)
            } else {
                line.help(status.detail.clone())
            });
        }
    }
    let close = row()
        .key(format!("tab-close-{index}"))
        .w(20.0)
        .h(20.0)
        .center()
        .radius(TAB_RADIUS)
        .hover(hover_overlay(p))
        .preserve_focus_on_press(true)
        .on_press(move |model: &mut Model, tx: &mut Tx| {
            crate::tabs::close_tab(model, at, index, tx);
            crate::tabs::focus_active(model, at, tx);
        })
        .child(text("×").color(theme::linear(p.muted)));
    let panes = crate::tabs::surfaces_of(&window.tabs[index].root);
    if !panes.is_empty() {
        let dots = panes
            .iter()
            .enumerate()
            .map(|(slot, &surface)| {
                let label = char::from(b'a' + slot as u8).to_string();
                let color = crate::tabs::shown_status(model, surface)
                    .and_then(|status| status.color)
                    .map(theme::linear)
                    .unwrap_or_else(|| theme::linear(p.accent));
                let current = window.tabs[index].mru == Some(surface);
                let size = if current { 8.0 } else { 6.0 };
                // The bell takes the dot's place in the same slot, so ringing
                // it swaps what is drawn without changing the tab's width.
                // The icon fills the slot: its 16 point viewBox at 8 points
                // is a hairline.
                let rang = model.terminal.get(surface).is_some_and(|host| host.bell);
                let shown = if rang {
                    icon(&crate::icons::BELL, 12.0).color(color)
                } else {
                    el().size(size, size).radius(size / 2.0).fill(color)
                };
                el().size(12.0, 12.0)
                    .center()
                    .child(shown.key(format!("tab-pane-{index}-{label}")).help(label))
            })
            .collect();
        let key = format!("tab-dots-{index}");
        tab = tab.child(dot_stack(dots, panes.len(), key, p));
    }
    tab.child(lines).child(close)
}

/// Dots arranged as a multi-pane tab arranges its panes: a single dot
/// inline, then columns of two; the cap is five dots, and `+N` takes the
/// sixth slot past them, in the caption's small face. Every slot is the
/// focused dot's size, so a larger dot grows in place instead of lifting
/// its column.
fn dot_stack(mut dots: Vec<El>, count: usize, key: String, p: &Palette) -> El {
    let shown = dots.len().min(5);
    let mut columns: Vec<Vec<El>> = (0..shown.div_ceil(2)).map(|_| Vec::new()).collect();
    for (slot, dot) in dots.drain(..shown).enumerate() {
        columns[slot / 2].push(el().size(8.0, 8.0).center().child(dot));
    }
    if count > shown {
        let more = text(format!("+{}", count - shown))
            .font(crate::settings_ui::kit(p).ty.caption().lh(7.0))
            .color(theme::linear(p.muted));
        if let Some(last) = columns.last_mut() {
            last.push(el().size(8.0, 8.0).center().child(more));
        }
    }
    let mut stack = row().gap(3.0).key(key);
    for column in columns {
        stack = stack.child(col().gap(2.0).children(column));
    }
    stack
}

/// Whether the tab style draws the subtitle line under the title.
fn shows_subtitle(model: &Model) -> bool {
    matches!(
        model.config.settings.tab_style,
        crate::settings::TabStyle::Detailed | crate::settings::TabStyle::Grouped
    )
}

/// The subtitle's characters, when the style draws it.
fn subtitle_chars(model: &Model, window: &Window, index: usize) -> usize {
    if shows_subtitle(model) {
        window.tabs[index]
            .status
            .as_ref()
            .map_or(0, |status| status.subtitle.chars().count())
    } else {
        0
    }
}

/// The characters a tab's text shows: the wider of its title and its subtitle
/// when the style draws both, else the title.
fn tab_text_chars(model: &Model, window: &Window, index: usize) -> usize {
    caption_in(window, model, index)
        .chars()
        .count()
        .max(subtitle_chars(model, window, index))
}

/// The width a tab's text asks for.
fn tab_desired(model: &Model, window: &Window, index: usize) -> f32 {
    tab_text_chars(model, window, index) as f32 * TAB_CHAR_W + TAB_OVERHEAD
}

/// The widths the tabs take. The minimum fits nine characters of text, or the
/// largest subtitle any tab shows when the style draws subtitles, so the
/// widest subtitle fits. When the bar can give every tab that minimum, each tab
/// keeps its desired width — so a fully populated one fits — and the leftover
/// is spread equally so the bar is filled exactly, never overflowing. When the
/// desired widths together overflow the bar, they are clamped between the
/// minimum and the median desired width — uniform enough that one long title
/// does not crowd out the rest — and the scroll row carries the overflow.
/// `reserved` is what collapsed groups take beside the tabs, freed when they
/// expand again.
fn tab_widths(
    model: &Model,
    window: &Window,
    cx: &Cx<Model>,
    indices: &[usize],
    reserved: f32,
) -> Vec<f32> {
    if indices.is_empty() {
        return Vec::new();
    }
    // The strip row is what the tabs share: the bar has already taken the
    // chrome padding and the caret and `+` pinned after it.
    let holder = cx.layout_size("tabs").map_or(800.0, |size| size[0]);
    // The group labels sit beside their tabs and take their own width, as
    // their last layout measured. The grouped style rows them above the tabs
    // and needs none of it here. Every strip child — tab or label — is
    // separated by the row's one gap, so budget gaps for all of them.
    let mut label_w = 0.0;
    let mut labels = 0usize;
    if !wants_grouped(model) {
        for block in crate::tabs::blocks(&window.tabs) {
            if let Some(group) = window.tabs[block.start]
                .group
                .and_then(|id| window.tab_groups.iter().find(|group| group.id == id))
            {
                label_w += cx
                    .layout_size(&format!("tab-group-{}", group.label))
                    .map_or(0.0, |s| s[0]);
                labels += 1;
            }
        }
    }
    let items = indices.len() + labels;
    let gaps = STRIP_GAP * items.saturating_sub(1) as f32;
    let n = indices.len() as f32;
    let available = (holder - gaps - label_w - reserved).max(0.0);
    let share = available / n;
    let desired: Vec<f32> = indices
        .iter()
        .map(|&index| tab_desired(model, window, index))
        .collect();
    // The minimum width fits nine characters, or the largest subtitle any tab
    // shows when the style draws subtitles — so the widest subtitle fits.
    let max_sub = indices
        .iter()
        .map(|&index| subtitle_chars(model, window, index))
        .max()
        .unwrap_or(0) as f32;
    let min_w = TAB_OVERHEAD + TAB_MIN_CHARS.max(max_sub) * TAB_CHAR_W;
    if share >= min_w {
        // Room for the minimum each: keep the desired widths (capped at the
        // share or the widest desire, whichever is larger, so a fully
        // populated tab fits) and grow the rest equally to fill the bar.
        let cap = share.max(desired.iter().copied().fold(0.0, f32::max));
        let mut widths: Vec<f32> = desired
            .iter()
            .map(|width| width.clamp(min_w, cap))
            .collect();
        let mut spare = available - widths.iter().sum::<f32>();
        if spare > 0.0 {
            while spare > 0.5 {
                let eligible: Vec<usize> = (0..widths.len())
                    .filter(|&index| widths[index] < cap)
                    .collect();
                if eligible.is_empty() {
                    break;
                }
                let share_spare = spare / eligible.len() as f32;
                let mut grown = 0.0;
                for index in eligible {
                    let take = share_spare.min(cap - widths[index]);
                    widths[index] += take;
                    grown += take;
                }
                if grown <= 0.0 {
                    break;
                }
                spare -= grown;
            }
            return widths;
        }
    }
    // Tight: the cap is the median desired width, so one long title cannot
    // make its tab wider than the rest; the minimum floors it.
    let mut sorted = desired.clone();
    sorted.sort_by(f32::total_cmp);
    let median = match sorted.len() {
        odd if odd % 2 == 1 => sorted[odd / 2],
        even => (sorted[even / 2 - 1] + sorted[even / 2]) / 2.0,
    };
    let cap = median.max(min_w);
    desired
        .iter()
        .map(|width| width.clamp(min_w, cap))
        .collect()
}

/// The width a collapsed block takes: its label with the count, above the
/// dot card. The label's measured width stands in until the first layout
/// pass has sized it.
fn collapsed_block_w(cx: &mut Cx<Model>, group: Option<&TabGroup>) -> f32 {
    let label_w = group.map_or(0.0, |group| {
        cx.layout_size(&format!("tab-group-{}", group.label))
            .map_or(COLLAPSED_TAB_W, |size| size[0])
    });
    label_w.max(COLLAPSED_TAB_W)
}

/// One dot per tab in a collapsed group — the pane dots' layout: the
/// selected tab's dot larger, `+N` in the sixth slot past five dots. A dot
/// selects its tab; the card around it presses open again.
fn group_dots(
    window: crate::model::WindowId,
    active: usize,
    group: &TabGroup,
    indices: &[usize],
    p: &Palette,
) -> El {
    let hue = group_color(group, p);
    let dots = indices
        .iter()
        .map(|&index| {
            let size = if index == active { 8.0 } else { 6.0 };
            el().key(format!("tab-dot-{index}"))
                .size(size, size)
                .radius(size / 2.0)
                .fill(hue)
                .preserve_focus_on_press(true)
                .on_press(move |model: &mut Model, tx: &mut Tx| {
                    if crate::tabs::select(model, window, index) {
                        crate::tabs::focus_active(model, window, tx);
                    }
                })
        })
        .collect();
    dot_stack(
        dots,
        indices.len(),
        format!("tab-dots-collapsed-{}", group.label),
        p,
    )
}

/// Points a block takes in the strip, its trailing gap included.
fn block_width(window: &Window, block: &Range<usize>, pitches: &[f32], cx: &mut Cx<Model>) -> f32 {
    let Some(group) = window.tabs[block.start]
        .group
        .and_then(|id| window.tab_groups.iter().find(|group| group.id == id))
    else {
        return pitches.iter().sum();
    };
    let label = cx
        .layout_size(&format!("tab-group-{}", group.label))
        .map_or(0.0, |size| size[0] + STRIP_GAP);
    let shown = if group.collapsed {
        usize::from(block.contains(&window.active))
    } else {
        block.len()
    };
    label + pitches.iter().take(shown).sum::<f32>()
}

/// How far item `me` of the drag's lane slides: the dragged one with the pointer, the ones
/// it passed by its width the other way.
fn slide(drag: Option<&StripDrag>, group: Option<TabGroupId>, me: usize, moved: f32) -> f32 {
    let Some(drag) = drag.filter(|drag| drag.group == group) else {
        return 0.0;
    };
    if me == drag.from {
        drag.dx
    } else if drag.from < me && me <= drag.to {
        -moved
    } else if drag.to <= me && me < drag.from {
        moved
    } else {
        0.0
    }
}

fn dragged(drag: Option<&StripDrag>, group: Option<TabGroupId>, me: usize) -> bool {
    drag.is_some_and(|drag| drag.group == group && drag.from == me)
}

/// The dragged item follows the pointer at once, above the rest; the others spring aside.
fn follow(el: El, dx: f32, dragged: bool) -> El {
    let el = el.offset(dx, 0.0);
    if dragged {
        el.raise().offset_motion(rune::Anim::INSTANT)
    } else {
        el
    }
}

/// Takes the press Rune runs after a drop, the one at the point it released.
fn take_drop(model: &mut Model, window: crate::model::WindowId, tx: &Tx) -> bool {
    let at = tx.press_point().map(|p| [p.window_x, p.window_y]);
    model
        .window_mut(window)
        .is_some_and(|w| w.strip.take_drop(at))
}

/// A press and release with little travel stays a click: only a move past [`DRAG_START`] starts the drag.
fn drag_strip(
    model: &mut Model,
    window: crate::model::WindowId,
    group: Option<TabGroupId>,
    from: usize,
    widths: &[f32],
    drag: &mut Drag,
    tx: &mut Tx,
) {
    match drag.phase {
        Phase::Down => {
            if let Some(w) = model.window_mut(window) {
                w.strip = StripGesture::Pressed;
            }
            tx.live_only();
        }
        Phase::Move => {
            if model.window(window).and_then(|w| w.strip.drag()).is_none() && drag.dx.abs() < DRAG_START {
                return;
            }
            // Held inside its lane, as a group's tab cannot leave the group.
            let before: f32 = widths[..from].iter().sum();
            let after: f32 = widths[from + 1..].iter().sum();
            let dx = drag.dx.clamp(-before, after);
            if let Some(w) = model.window_mut(window) {
                w.strip = StripGesture::Dragging(StripDrag {
                    group,
                    from,
                    to: crate::tabs::landing(widths, from, dx),
                    dx,
                });
            }
        }
        Phase::Up => {
            let done = model
                .window_mut(window)
                .and_then(|w| match std::mem::take(&mut w.strip) {
                    StripGesture::Dragging(done) => Some(done),
                    _ => None,
                });
            let Some(done) = done else {
                return;
            };
            if drag.cancelled() {
                return;
            }
            match done.group {
                None => crate::tabs::move_block(model, window, done.from, done.to),
                Some(group) => crate::tabs::move_in_group(model, window, group, done.from, done.to),
            }
            // Rune queues the press after a release only within CLICK_SLOP, which DRAG_START mirrors.
            if drag.dx.abs() <= DRAG_START && drag.dy.abs() <= DRAG_START {
                if let Some(w) = model.window_mut(window) {
                    w.strip = StripGesture::Dropped(drag.window_point());
                }
            }
            crate::tabs::focus_active(model, window, tx);
        }
    }
}

/// A press collapses the group to this label, or opens it again.
fn group_label(
    _model: &Model,
    window: crate::model::WindowId,
    group: &TabGroup,
    count: usize,
    tab_h: f32,
    small: bool,
    framed: bool,
    show_count: bool,
    p: &Palette,
) -> El {
    let hue = group_color(group, p);
    let id = group.id;
    let label = group.label.as_str();
    let caption = if show_count && group.collapsed {
        format!("{label} | {count}")
    } else {
        label.to_owned()
    };
    let at = window;
    let mut label_el = row()
        .key(format!("tab-group-{label}"))
        .preserve_focus_on_press(true)
        .on_press(move |model: &mut Model, tx: &mut Tx| {
            if take_drop(model, at, tx) {
                return;
            }
            if let Some(group) = model
                .window_mut(at)
                .and_then(|window| window.tab_groups.iter_mut().find(|group| group.id == id))
            {
                group.collapsed = !group.collapsed;
            }
            crate::tabs::focus_active(model, at, tx);
        })
        .on_secondary_press_local(move |model: &mut Model, point, tx| {
            group_menu(model, at, id, point.window(), tx);
        })
        .h(tab_h)
        .pl(10.0)
        .pr(10.0)
        .center_y()
        .radius(TAB_RADIUS);
    if framed {
        let mut border = hue;
        border.a = 0.5;
        label_el = label_el.border(1.0, border);
    }
    // Deselected chrome sits a step quieter than the focused tab's frame.
    let mut dim = hue;
    dim.a = 0.5;
    label_el.child({
        let label = text(caption).color(dim).truncate();
        if small {
            label.font(crate::settings_ui::kit(p).ty.caption())
        } else {
            label
        }
    })
}

/// The group's color behind its collapsed card, faint enough for the text on it.
fn wash(mut hue: Color) -> Color {
    hue.a = 0.12;
    hue
}

/// A lost group is greyed out.
fn group_color(group: &TabGroup, p: &Palette) -> Color {
    match group.lost {
        true => theme::linear(p.muted),
        false => label_color(&group.label, p),
    }
}

/// A hue from the group's name, so a session keeps its color across runs. A light
/// background takes a darker value to keep the text readable.
fn label_color(label: &str, p: &Palette) -> Color {
    let mut hasher = DefaultHasher::new();
    label.hash(&mut hasher);
    let bits = hasher.finish();
    let h = f64::from((bits >> 32) as u32 ^ bits as u32) / f64::from(u32::MAX);
    let [r, g, b, _] = theme::channels(p.bg);
    let light = 0.2126 * r + 0.7152 * g + 0.0722 * b > 0.5;
    let v = if light { 0.6 } else { 0.9 };
    let rgb = okhsl::Okhsv { h, s: 0.7, v }.to_srgb();
    theme::linear(u32::from(rgb.r) << 16 | u32::from(rgb.g) << 8 | u32::from(rgb.b))
}

fn new_tab_button(tab_h: f32, window: crate::model::WindowId, p: &Palette) -> El {
    let size = tab_h - 8.0;
    row()
        .key("tab-new")
        .w(size)
        .h(size)
        .center()
        .radius(TAB_RADIUS)
        .hover(hover_overlay(p))
        .preserve_focus_on_press(true)
        .on_press(move |model: &mut Model, tx: &mut Tx| {
            crate::tabs::open(model, window);
            crate::tabs::reveal(model, window, tx);
        })
        // A right-click offers the profiles instead of opening the default.
        .on_secondary_press_local(move |model: &mut Model, point, tx| {
            new_tab_menu(model, window, point.window(), tx);
        })
        .child(text("+").color(theme::linear(p.muted)))
}

/// The `+` button's right-click: a new tab in any registered profile, the
/// default first and marked as such.
fn new_tab_menu(
    model: &Model,
    window: crate::model::WindowId,
    at: rune::PointerPress,
    tx: &mut Tx,
) {
    let default = model.config.default_profile_name().to_owned();
    let mut names: Vec<String> = model.config.profile_names().map(str::to_owned).collect();
    names.sort_by_key(|name| (name != &default, name.clone()));
    let mut menu = PopupMenu::new();
    for name in names {
        let label = if name == default {
            format!("New Tab: {name} (default)")
        } else {
            format!("New Tab: {name}")
        };
        menu = menu.item(PopupItem::new(format!("new-tab-profile:{name}"), label));
    }
    tx.popup_menu(menu, at, move |model: &mut Model, picked, tx| {
        let Some(name) = picked.and_then(|id| id.strip_prefix("new-tab-profile:")) else {
            return;
        };
        crate::tabs::open_with_profile(model, window, name);
        crate::tabs::reveal(model, window, tx);
    });
}

/// The caret beside `+` that opens the vertical tab list. Its press toggles
/// the panel; the popover itself is built in [`view`].
fn vertical_tabs_button(
    model: &Model,
    tab_h: f32,
    window: crate::model::WindowId,
    p: &Palette,
) -> El {
    let size = tab_h - 8.0;
    let open = model.window(window).is_some_and(|w| w.vertical_tabs_open);
    let glyph = crate::settings_ui::kit(p).glyph;
    row()
        .key("tab-vertical-toggle")
        .w(size)
        .h(size)
        .center()
        .radius(TAB_RADIUS)
        .hover(hover_overlay(p))
        .preserve_focus_on_press(true)
        .on_press(move |model: &mut Model| {
            let open = model.window(window).is_some_and(|w| w.vertical_tabs_open);
            model.set_vertical_tabs(window, !open);
        })
        .child(
            icon(
                if open {
                    glyph.chevron_up
                } else {
                    glyph.chevron_down
                },
                12.0,
            )
            .color(theme::linear(p.muted)),
        )
}

/// The vertical list of the window's tabs, strip order, every tab shown even
/// when its group is collapsed: the panel is how a hidden tab is reached.
fn vertical_tabs(model: &Model, window: crate::model::WindowId, p: &Palette) -> El {
    let held = model.window(window).expect("a window");
    let k = crate::settings_ui::kit(p);
    let query = held.tab_search.text.trim().to_lowercase();
    let matches = |index: usize| {
        if query.is_empty() {
            return true;
        }
        let tab = &held.tabs[index];
        caption_in(held, model, index).to_lowercase().contains(&query)
            || thin_caption(model, tab.clone()).to_lowercase().contains(&query)
    };
    let mut rows = col().key("vertical-tabs").w_full().gap(2.0);
    let mut any = false;
    let mut group_shown: Option<TabGroupId> = None;
    for (index, tab) in held.tabs.iter().enumerate() {
        let group = tab
            .group
            .and_then(|id| held.tab_groups.iter().find(|g| g.id == id));
        let header = (wants_grouped(model))
            .then_some(group)
            .flatten()
            .filter(|group| group_shown != Some(group.id) && matches(index));
        if let Some(group) = header {
            group_shown = Some(group.id);
            rows = rows.child(
                text(group.label.clone())
                    .key(format!("vertical-tab-group-{}", group.label))
                    .font(k.ty.caption())
                    .color(theme::linear(p.muted))
                    .truncate()
                    .px(10.0)
                    .pt(6.0),
            );
        }
        if matches(index) {
            any = true;
            rows = rows.child(vertical_tab_row(model, held, window, index, p, &k));
        }
    }
    if !any {
        rows = rows.child(
            text("No matching tabs")
                .key("vertical-tabs-empty")
                .font(k.ty.ui)
                .color(theme::linear(p.muted))
                .px(10.0)
                .py(8.0),
        );
    }
    rows
}

/// One tab in [`vertical_tabs`]: a leading status dot (or the bell), the
/// title, the caption as description, and a close button outside the press
/// target so pressing it does not also select the tab.
fn vertical_tab_row(
    model: &Model,
    window: &Window,
    at: crate::model::WindowId,
    index: usize,
    p: &Palette,
    k: &Kit,
) -> El {
    let tab = &window.tabs[index];
    let active = window.active;
    let surface = crate::tabs::surface_of(tab);
    let bell = surface
        .and_then(|id| model.terminal.get(id))
        .is_some_and(|host| host.bell);
    let dot_color = surface
        .and_then(|id| crate::tabs::shown_status(model, id))
        .and_then(|status| status.color)
        .map(theme::linear)
        .unwrap_or_else(|| theme::linear(p.accent));
    let mut row = ListRow::new(caption_in(window, model, index))
        .key(format!("vertical-tab-{index}"))
        .selected(index == active)
        .on_press(move |model: &mut Model, tx: &mut Tx| {
            crate::tabs::select(model, at, index);
            // The strip may have scrolled past this tab; bring it back before
            // the panel closes over it.
            crate::tabs::reveal(model, at, tx);
            if let Some(w) = model.window_mut(at) {
                w.vertical_tabs_open = false;
                w.tab_search = rune::TextEdit::new("");
            }
        });
    // The status subtitle when the program sent one; the caption only when
    // the tab has a known cwd to place, since a group's label already says
    // where a session lives.
    let subtitle = tab
        .status
        .as_ref()
        .map(|status| status.subtitle.trim())
        .filter(|subtitle| !subtitle.is_empty());
    if let Some(subtitle) = subtitle {
        row = row.description(subtitle.to_owned());
    } else if crate::tabs::cwd(model, tab).is_some() {
        row = row.description(thin_caption(model, tab.clone()));
    }
    if bell {
        row = row.leading(icon(&crate::icons::BELL, 14.0).color(dot_color));
    } else {
        row = row.leading(el().size(8.0, 8.0).radius(4.0).fill(dot_color));
    }
    row.trailing(
        IconButton::new(k.glyph.close)
            .variant(IconButtonVariant::Ghost)
            .control_size(rune_kit::ControlSize::Mini)
            .label("Close tab")
            .on_press(move |model: &mut Model, tx: &mut Tx| {
                crate::tabs::close_tab(model, at, index, tx);
            })
            .build(k)
            .key(format!("vertical-tab-close-{index}")),
    )
    .build(k)
}

/// A tmux tab tells hiding its window, killing it, and leaving the session apart.
fn tab_menu(
    model: &Model,
    window: crate::model::WindowId,
    index: usize,
    at: rune::PointerPress,
    tx: &mut Tx,
) {
    let lost = model
        .tab(window, index)
        .and_then(|tab| tab.group)
        .and_then(|id| group_of(model, window, id))
        .is_some_and(|group| group.lost);
    let menu = if lost {
        PopupMenu::new()
            .item(PopupItem::new("reconnect", "Reconnect"))
            .separator()
            .item(PopupItem::new("detach", "Detach Session"))
            .item(PopupItem::new("save-profile", "Save as Profile…"))
    } else if crate::mux::window_of(model, window, index).is_some() {
        PopupMenu::new()
            .item(PopupItem::new("hide", "Hide Window"))
            .item(PopupItem::new("kill", "Close Window"))
            .separator()
            .item(PopupItem::new("detach", "Detach Session"))
            .item(PopupItem::new("save-profile", "Save as Profile…"))
    } else {
        PopupMenu::new().item(PopupItem::new("close", "Close Tab"))
    };
    // The strip can change while the menu is open, so the pick resolves a
    // stable leaf id back to an index instead of trusting menu time's
    // (closing.rs takes the same care).
    let leaf = model
        .tab(window, index)
        .map_or(LeafId(0), |tab| tab.focused);
    tx.popup_menu(menu, at, move |model: &mut Model, picked, tx| {
        let index = model.window(window).and_then(|w| {
            w.tabs
                .iter()
                .position(|tab| crate::split::contains_leaf(&tab.root, leaf))
        });
        let Some(index) = index else {
            return;
        };
        tab_action(model, window, index, picked, tx)
    });
}

/// The session as a whole: leaving it, and saving it.
fn group_menu(
    model: &Model,
    window: crate::model::WindowId,
    group: TabGroupId,
    at: rune::PointerPress,
    tx: &mut Tx,
) {
    if !model
        .window(window)
        .is_some_and(|window| window.tabs.iter().any(|tab| tab.group == Some(group)))
    {
        return;
    }
    let lost = group_of(model, window, group).is_some_and(|group| group.lost);
    let mut menu = PopupMenu::new();
    if lost {
        menu = menu
            .item(PopupItem::new("reconnect", "Reconnect"))
            .separator();
    }
    let menu = menu
        .item(PopupItem::new("detach", "Detach Session"))
        .item(PopupItem::new("save-profile", "Save as Profile…"));
    tx.popup_menu(menu, at, move |model: &mut Model, picked, tx| {
        let index = model
            .window(window)
            .and_then(|window| window.tabs.iter().position(|tab| tab.group == Some(group)));
        let Some(index) = index else {
            return;
        };
        tab_action(model, window, index, picked, tx)
    });
}

fn tab_action(
    model: &mut Model,
    window: crate::model::WindowId,
    index: usize,
    picked: Option<&str>,
    tx: &mut Tx,
) {
    match picked {
        Some("hide" | "close") => crate::tabs::close(model, window, index, tx),
        Some("kill") => crate::tabs::kill_window(model, window, index, tx),
        Some("reconnect") => crate::mux::reconnect(model, window, index),
        Some("detach") => crate::mux::detach(model, window, index, tx),
        Some("save-profile") => crate::mux::ask_profile_name(model, window, index),
        _ => {}
    }
}

pub(crate) fn hover_overlay(p: &Palette) -> Color {
    let mut c = theme::linear(p.fg);
    c.a = 0.10;
    c
}

fn group_of(model: &Model, window: crate::model::WindowId, id: TabGroupId) -> Option<TabGroup> {
    model.tab_group(window, id)
}

/// The machine's own name, for the label above a local tab.
fn local_host() -> String {
    #[cfg(not(windows))]
    let host = rustix::system::uname()
        .nodename()
        .to_string_lossy()
        .into_owned();
    #[cfg(windows)]
    let host = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "local".to_owned());
    host.split('.')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or("local")
        .to_owned()
}

/// `~/…` for a path under the home directory, so the caption stays short.
fn shorten_home(path: &str) -> String {
    let Ok(home) = etcetera::home_dir() else {
        return path.to_owned();
    };
    let home = home.to_string_lossy();
    path.strip_prefix(home.as_ref())
        .map(|rest| format!("~{rest}"))
        .unwrap_or_else(|| path.to_owned())
}

/// The plain text above an ungrouped tab: where its shell lives.
fn thin_caption(model: &Model, tab: Tab) -> String {
    let profile = model.config.profile(&tab.profile);
    let remote = tab
        .group
        .and_then(|group| crate::mux::host_of(model, group));
    let host = remote
        .or_else(|| profile.and_then(|profile| profile.host.as_deref()))
        .filter(|host| !host.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(local_host);
    let cwd = crate::tabs::cwd(model, &tab).map(|cwd| shorten_home(&cwd));
    match cwd {
        Some(cwd) => format!("{host}: {cwd}"),
        None if remote.is_some() => format!("{host}:"),
        None => host,
    }
}

/// The text a tab's title line draws: the program's OSC 7501 title, else the
/// terminal title, else the multiplexer's window name, else what this window
/// knows of the tab. `window` is the caller's held window, when it has one.
fn caption_in(window: &Window, model: &Model, index: usize) -> String {
    let Some(tab) = window.tabs.get(index) else {
        return "rune-term".to_string();
    };
    // A program that names its session in OSC 7501 owns the tab's name; the
    // OSC title, the window name and the fallback are for when it sends none.
    let non_empty = |text: &str| {
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_owned())
    };
    let title = tab
        .status
        .as_ref()
        .and_then(|status| non_empty(&status.title))
        .or_else(|| non_empty(&tab.title))
        .or_else(|| tab.window_name.as_deref().and_then(non_empty))
        .unwrap_or_else(|| fallback_caption(model, window, tab));
    title
}

/// The caption with a window of its own, for code that holds none.
#[cfg(all(test, not(feature = "pty")))]
pub(crate) fn caption_for_test(model: &Model, index: usize) -> String {
    let window = model.window(0).expect("a window");
    caption_in(&window, model, index)
}

/// A name for a tab whose shell cleared its title, from what this window knows.
fn fallback_caption(model: &Model, window: &Window, tab: &Tab) -> String {
    if let Some(program) =
        crate::tabs::surface_of(tab).and_then(|surface| model.shared.running(surface))
    {
        return program;
    }
    if let Some(group) = tab
        .group
        .and_then(|id| window.tab_groups.iter().find(|group| group.id == id))
    {
        return group.label.clone();
    }
    let profile = model.config.profile(&tab.profile);
    if let Some(shell) = profile
        .and_then(|profile| profile.shell.as_ref())
        .and_then(|shell| shell.program.as_deref())
        .filter(|program| !program.trim().is_empty())
    {
        return std::path::Path::new(shell).file_name().map_or_else(
            || shell.to_owned(),
            |name| name.to_string_lossy().into_owned(),
        );
    }
    profile
        .and_then(|profile| profile.cwd.as_deref())
        .filter(|cwd| !cwd.trim().is_empty())
        .unwrap_or("rune-term")
        .to_owned()
}

#[cfg(all(test, not(feature = "pty")))]
mod tests {
    use super::*;

    use rune::{Env, Runtime};

    #[test]
    fn a_group_color_stands_out_on_every_builtin_theme() {
        let luminance = |c: Color| 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b;
        for palette in theme::builtins() {
            let bg = luminance(theme::linear(palette.bg));
            for name in [
                "0",
                "1",
                "work",
                "tmux",
                "rune-term",
                "ssh",
                "logs",
                "build",
            ] {
                let fg = luminance(label_color(name, palette));
                let ratio = (fg.max(bg) + 0.05) / (fg.min(bg) + 0.05);
                assert!(ratio >= 3.0, "{name} on {}: {ratio:.2}", palette.name);
            }
        }
    }

    fn tab_h() -> f32 {
        tab_box_height(TITLEBAR_H)
    }

    fn host() -> Model {
        let mut model = crate::model::init();
        crate::delegate::setup(&mut model, std::sync::Arc::new(|| {}));
        model
    }

    /// The title line's sources, in order: the 7501 record title, the OSC
    /// title, the multiplexer's window name, then the window's own guess.
    #[test]
    fn a_tab_caption_prefers_the_record_then_osc_then_window_name() {
        let mut model = host();
        {
            let tab = &mut model.window_mut(0).unwrap().tabs[0];
            tab.title.clear();
            tab.window_name = Some("tmux name".to_owned());
        }
        assert_eq!(caption_for_test(&model, 0), "tmux name");
        model.window_mut(0).unwrap().tabs[0].title = "OSC name".to_owned();
        assert_eq!(caption_for_test(&model, 0), "OSC name");
        model.window_mut(0).unwrap().tabs[0].status = Some(TabStatus {
            title: "record name".to_owned(),
            ..TabStatus::default()
        });
        assert_eq!(caption_for_test(&model, 0), "record name");
        // A blank field is no name, so the next source shows.
        model.window_mut(0).unwrap().tabs[0]
            .status
            .as_mut()
            .unwrap()
            .title = "  ".to_owned();
        assert_eq!(caption_for_test(&model, 0), "OSC name");
    }

    #[test]
    fn the_grouped_label_row_names_host_and_cwd() {
        let mut model = host();
        crate::tabs::open(&mut model, 0);
        let active = model.active(0);
        let tab = model.window(0).unwrap().tabs[active].clone();
        assert_eq!(thin_caption(&model, tab), local_host(), "no cwd yet");
        let active = model.active(0);
        let surface = crate::tabs::surface_of(&model.window(0).unwrap().tabs[active]).unwrap();
        // What the bash integration emits: the short $HOSTNAME, while
        // gethostname may return the FQDN — both must be accepted.
        let host = local_host();
        let short = host.split('.').next().unwrap_or(&host);
        model
            .terminal
            .get(surface)
            .unwrap()
            .surface
            .inject_output(format!("\x1b]7;file://{short}/Users/lu_zero/work\x07").as_bytes());
        let active = model.active(0);
        let tab = model.window(0).unwrap().tabs[active].clone();
        let home = etcetera::home_dir().expect("home");
        let expected_cwd = if home.to_string_lossy().as_ref() == "/Users/lu_zero" {
            "~/work".to_owned()
        } else {
            "/Users/lu_zero/work".to_owned()
        };
        assert_eq!(
            thin_caption(&model, tab),
            format!("{}: {expected_cwd}", local_host())
        );
    }

    fn rect(rt: &Runtime<Model>, key: &str) -> [f32; 4] {
        rt.presented(key)
            .unwrap_or_else(|| panic!("missing {key}"))
            .0
    }

    /// A right-click on `+` offers every profile, the default first, and a
    /// pick opens a tab in it; a left click still opens the default tab.
    #[test]
    fn a_right_click_on_plus_offers_the_profiles() {
        let mut model = host();
        model.config.ensure_profile("Work");
        let mut rt = Runtime::new(model, view, (800.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let (x, y) = rt.find("tab-new").expect("the + button");
        rt.secondary_down(x, y);
        rt.secondary_up(x, y);
        rt.frame(0.0);
        let default = rt.state.config.default_profile_name().to_owned();
        // The popup opens after layout: resolving it is how a test reads it.
        rt.resolve_popup(Some("new-tab-profile:Work"))
            .expect("the Work item");
        let active = rt.state.active(0);
        assert_eq!(rt.state.window(0).unwrap().tabs[active].profile, "Work");
        // A left click opens the default profile.
        let (x, y) = rt.find("tab-new").expect("the + button");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        let active = rt.state.active(0);
        assert_eq!(rt.state.window(0).unwrap().tabs[active].profile, default);
    }

    /// A bell does not change a tab's size: its marker always occupies the
    /// same cells, so ringing and clearing one only repaints them.
    #[test]
    fn a_bell_does_not_resize_its_tab() {
        let mut model = host();
        model.window_mut(0).unwrap().tabs[0].title = "rune-term".into();
        // The active tab is the one a bell is drawn on (the strip follows
        // its shown pane), so ring on tab 0's surface.
        let surface = crate::tabs::surface_of(&model.window(0).unwrap().tabs[0]).unwrap();
        let mut rt = Runtime::new(model, view, (900.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let dot = |rt: &Runtime<Model>| {
            rt.elements()
                .into_iter()
                .rev()
                .find(|el| el.key.as_deref() == Some("tab-pane-0-a"))
                .expect("the dot")
        };
        let before = rect(&rt, "tab-0")[2];
        rt.state.terminal.get_mut(surface).unwrap().bell = true;
        rt.frame(0.0);
        let rung = rect(&rt, "tab-0")[2];
        // The bell takes the dot's place in the same 8pt slot, so the tab
        // keeps its width and the mark is where the eye already is.
        // Ringing replaces the dot with the bell, drawn whole: the smallest
        // element in the slot grows from the dot's 6 points to the icon.
        let slot = dot(&rt).rect;
        let smallest = |rt: &Runtime<Model>| {
            rt.elements()
                .into_iter()
                .filter(|el| el.rect[0] >= slot[0] - 0.5 && el.rect[2] <= slot[2] + 0.5)
                .map(|el| el.rect[2])
                .fold(f32::MAX, f32::min)
        };
        assert!(
            smallest(&rt) <= 6.0,
            "the dot is drawn without a bell: {}",
            smallest(&rt)
        );
        rt.state.terminal.get_mut(surface).unwrap().bell = false;
        rt.frame(0.0);
        let cleared = rect(&rt, "tab-0")[2];
        assert!(
            smallest(&rt) <= 6.0,
            "the dot comes back when the bell clears"
        );
        assert_eq!(before, rung, "the bell grew the tab");
        assert_eq!(before, cleared, "clearing it shrank the tab");
    }

    #[test]
    fn a_tab_stays_wide_enough_to_hit() {
        let mut model = host();
        model.window_mut(0).unwrap().tabs[0].title = "x".into();
        crate::tabs::open(&mut model, 0);
        model.window_mut(0).unwrap().tabs[1].title =
            "a-very-long-shell-title-that-would-otherwise-eat-the-strip".into();
        for _ in 0..8 {
            crate::tabs::open(&mut model, 0);
        }
        let mut rt = Runtime::new(model, view, (800.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        for index in 0..10 {
            let tab = rect(&rt, &format!("tab-{index}"));
            assert!(
                tab[2] >= TAB_MIN - 0.5,
                "tab {index} is too narrow to hit: {}",
                tab[2]
            );
            assert!(
                (tab[3] - tab_h()).abs() < 0.5,
                "tab {index} height {}",
                tab[3]
            );
        }
    }

    /// Every style keeps the caret and `+` pinned at the strip's end, outside
    /// the scrolling row: `+` ends where the padding begins, with no dead gap
    /// after it. A session group's label sits beside its tabs and takes its
    /// own width, which the tabs leave room for once it has been measured.
    #[test]
    fn every_tab_style_pins_the_buttons_at_the_strip_end() {
        for style in [
            crate::settings::TabStyle::Compact,
            crate::settings::TabStyle::Detailed,
            crate::settings::TabStyle::Grouped,
        ] {
            let mut model = host();
            model.config.settings.tab_style = style;
            model.window_mut(0).unwrap().tabs[0].title = "rune-term".into();
            let group = crate::chrome::TabGroupId(7);
            model
                .window_mut(0)
                .unwrap()
                .tab_groups
                .push(crate::chrome::TabGroup {
                    id: group,
                    label: "testing-rune-term@thalia".to_owned(),
                    collapsed: false,
                    lost: false,
                });
            for title in ["vibe-rs", "opencode", "vibe-rs"] {
                crate::tabs::open(&mut model, 0);
                let index = model.window(0).unwrap().tabs.len() - 1;
                model.window_mut(0).unwrap().tabs[index].title = title.into();
                model.window_mut(0).unwrap().tabs[index].group = Some(group);
            }
            let mut rt = Runtime::new(model, view, (900.0, 500.0), Env::new(true, 1.0));
            rt.frame(0.0);
            rt.frame(0.0);
            let strip = rect(&rt, "rune-term-root");
            let label = rect(&rt, "tab-group-testing-rune-term@thalia");
            assert!(label[2] > 40.0, "the label was measured: {label:?}");
            let tabs = rt.presented("tabs").expect("the tab row").0;
            let caret = rect(&rt, "tab-vertical-toggle");
            let button = rect(&rt, "tab-new");
            assert!(tabs[0] + tabs[2] <= caret[0], "{style:?}: the tabs clip at the caret");
            assert!(caret[0] + caret[2] <= button[0], "the caret sits before +");
            let end = button[0] + button[2];
            assert!(
                end <= strip[0] + strip[2] - 9.0,
                "{style:?}: the buttons overrun the strip by {}",
                end - (strip[0] + strip[2] - 10.0)
            );
            let gap_after = strip[0] + strip[2] - 10.0 - end;
            assert!(
                gap_after.abs() < 1.5,
                "{style:?}: {gap_after} wasted after the button"
            );
        }
    }

    #[test]
    fn tabs_share_the_bar_up_to_the_count_cap() {
        let mut model = host();
        model.window_mut(0).unwrap().tabs[0].title = "x".into();
        crate::tabs::open(&mut model, 0);
        model.window_mut(0).unwrap().tabs[1].title =
            "a-title-long-enough-to-need-more-room-here".into();
        let mut rt = Runtime::new(model, view, (1200.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let widths: Vec<f32> = (0..2)
            .map(|index| rect(&rt, &format!("tab-{index}"))[2])
            .collect();
        let holder = rt.presented("tabs").expect("the strip").0[2];
        assert!(
            widths.iter().all(|width| *width >= TAB_MIN * 2.0),
            "each tab reaches at least twice the minimum: {widths:?}"
        );
        assert!(
            (widths[0] - widths[1]).abs() < 1.0,
            "both tabs reach the equal share: {widths:?}"
        );
        assert!(
            widths.iter().sum::<f32>() <= holder + 1.0,
            "the strip does not overflow: {widths:?} in {holder}"
        );
    }

    /// One gap between every pair of strip items — tab or group label, within
    /// a group or across the block boundary — and the tabs fill the bar: no
    /// dead space after the last one.
    #[test]
    fn tabs_have_one_uniform_gap_and_fill_the_bar() {
        for grouped in [false, true] {
            let mut model = host();
            if grouped {
                model.config.settings.tab_style = crate::settings::TabStyle::Grouped;
            }
            let g1 = crate::chrome::TabGroupId(7);
            let g2 = crate::chrome::TabGroupId(8);
            if grouped {
                for (id, label) in [(g1, "0@thalia"), (g2, "33@thalia")] {
                    model.window_mut(0).unwrap().tab_groups.push(crate::chrome::TabGroup {
                        id,
                        label: label.into(),
                        collapsed: false,
                        lost: false,
                    });
                }
            }
            let titles = ["rune-term", "maki", "opencode", "claude"];
            model.window_mut(0).unwrap().tabs[0].title = titles[0].into();
            model.window_mut(0).unwrap().tabs[0].group = Some(g1);
            for (k, title) in titles[1..].iter().enumerate() {
                crate::tabs::open(&mut model, 0);
                let index = model.window(0).unwrap().tabs.len() - 1;
                model.window_mut(0).unwrap().tabs[index].title = (*title).to_owned();
                model.window_mut(0).unwrap().tabs[index].group = Some(if k < 2 { g1 } else { g2 });
            }
            let mut rt = Runtime::new(model, view, (1450.0, 500.0), Env::new(true, 1.0));
            rt.frame(0.0);
            rt.frame(0.0);
            rt.frame(0.0);
            let tabs = rt.presented("tabs").expect("the tab row").0;
            let mut items: Vec<(f32, f32)> = rt
                .elements()
                .into_iter()
                .filter_map(|el| {
                    let key = el.key?;
                    let is_tab = key
                        .strip_prefix("tab-")
                        .is_some_and(|rest| rest.chars().all(|c| c.is_ascii_digit()));
                    let is_label = !grouped && key.starts_with("tab-group-");
                    (is_tab || is_label).then_some((el.rect[0], el.rect[2]))
                })
                .collect();
            items.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
            for pair in items.windows(2) {
                let gap = pair[1].0 - (pair[0].0 + pair[0].1);
                assert!(
                    (gap - STRIP_GAP).abs() < 0.5,
                    "grouped={grouped}: gap between strip items is {gap}, not {STRIP_GAP}"
                );
            }
            let last_end = items.last().unwrap().0 + items.last().unwrap().1;
            assert!(
                (tabs[0] + tabs[2] - last_end).abs() < 1.5,
                "grouped={grouped}: the tabs do not fill the bar: last item ends {last_end:.1} of {:.1}",
                tabs[0] + tabs[2]
            );
        }
    }

    /// With room in the bar, a fully populated tab keeps its whole title
    /// instead of truncating at the equal share, and the bar still fills.
    #[test]
    fn a_fully_populated_tab_fits_when_the_bar_has_room() {
        let mut model = host();
        model.window_mut(0).unwrap().tabs[0].title = "vibe-rs".into();
        for title in ["opencode", "a-very-long-session-title-here"] {
            crate::tabs::open(&mut model, 0);
            let index = model.window(0).unwrap().tabs.len() - 1;
            model.window_mut(0).unwrap().tabs[index].title = title.into();
        }
        let mut rt = Runtime::new(model, view, (700.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(0.0);
        let tabs = rt.presented("tabs").expect("the tab row").0;
        let label = rect(&rt, "tab-label-2");
        assert!(
            label[2] >= 28.0 * TAB_CHAR_W - 1.0,
            "the long title truncates: label {:.1} of {:.1}",
            label[2],
            28.0 * TAB_CHAR_W
        );
        let last = rect(&rt, "tab-2");
        assert!(
            (tabs[0] + tabs[2] - (last[0] + last[2])).abs() < 1.5,
            "the bar is not filled: last tab ends {:.1} of {:.1}",
            last[0] + last[2],
            tabs[0] + tabs[2]
        );
    }

    /// In a style that draws subtitles, the minimum width fits the largest
    /// subtitle present, so no tab truncates it.
    #[test]
    fn the_minimum_width_fits_the_largest_subtitle() {
        let mut model = host();
        model.config.settings.tab_style = crate::settings::TabStyle::Detailed;
        model.window_mut(0).unwrap().tabs[0].title = "rune-term".into();
        for _ in 1..10 {
            crate::tabs::open(&mut model, 0);
        }
        // The widest subtitle among the tabs.
        model.window_mut(0).unwrap().tabs[4].status = Some(crate::chrome::TabStatus {
            subtitle: "working · opencode".into(),
            indicator: "working".into(),
            ..Default::default()
        });
        let mut rt = Runtime::new(model, view, (500.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(0.0);
        let widths: Vec<f32> = (0..10).map(|i| rect(&rt, &format!("tab-{i}"))[2]).collect();
        let min_needed = TAB_OVERHEAD + 18.0 * TAB_CHAR_W;
        assert!(
            widths.iter().all(|w| *w >= min_needed - 1.0),
            "a tab is narrower than the largest subtitle needs: {widths:?} vs {min_needed:.1}"
        );
        let subtitle = rect(&rt, "tab-subtitle-4");
        assert!(
            subtitle[2] >= 18.0 * TAB_CHAR_W - 1.0,
            "the subtitle truncates: {:.1}",
            subtitle[2]
        );
    }

    /// In a dense strip the cap is the median desired width, so every tab is
    /// the same width and still fits the nine-character minimum; the overflow
    /// scrolls.
    #[test]
    fn a_dense_strip_caps_every_tab_at_the_median() {
        let titles = [
            "rune-term",
            "rune-term",
            "claude",
            "let's review this PR",
            "mneme",
            "OC | Evaluating",
            "mneme",
            "claude",
            "mneme",
            "claude",
            "OC | PHOTON impl",
        ];
        let mut model = host();
        model.window_mut(0).unwrap().tabs[0].title = titles[0].into();
        for title in &titles[1..] {
            crate::tabs::open(&mut model, 0);
            let index = model.window(0).unwrap().tabs.len() - 1;
            model.window_mut(0).unwrap().tabs[index].title = (*title).to_owned();
        }
        let mut rt = Runtime::new(model, view, (1100.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(0.0);
        let widths: Vec<f32> = (0..titles.len())
            .map(|i| rect(&rt, &format!("tab-{i}"))[2])
            .collect();
        let min = widths.iter().copied().fold(f32::MAX, f32::min);
        let max = widths.iter().copied().fold(0.0, f32::max);
        assert!(
            min >= TAB_MIN - 0.5,
            "a tab fits less than nine characters: {widths:?}"
        );
        assert!(
            max - min < 1.5,
            "the cap is not the median, tabs differ: {widths:?}"
        );
        // The minimum tab really shows nine characters.
        let label = rect(&rt, "tab-label-3");
        assert!(
            label[2] >= TAB_MIN_CHARS * TAB_CHAR_W - 1.0,
            "the minimum tab shows less than nine characters: {:.1}",
            label[2]
        );
    }

    #[test]
    fn a_truncated_tab_title_offers_its_whole_text_as_a_tooltip() {
        let title = "a-very-long-shell-title-that-would-otherwise-eat-the-strip";
        let mut model = host();
        model.window_mut(0).unwrap().tabs[0].title = title.into();
        let mut rt = Runtime::new(model, view, (500.0, 500.0), Env::new(true, 1.0));
        let help = |rt: &Runtime<Model>| {
            rt.elements()
                .into_iter()
                .find(|el| el.key.as_deref() == Some("tab-label-0"))
                .and_then(|el| el.help)
        };
        rt.frame(0.0);
        assert_eq!(
            help(&rt).as_deref(),
            Some(title),
            "the cut title is offered whole"
        );
        rt.update(|model, _| model.window_mut(0).unwrap().tabs[0].title = "zsh".into());
        rt.frame(0.0);
        assert_eq!(
            help(&rt).as_deref(),
            Some("zsh"),
            "a short title is the whole tooltip"
        );
    }

    #[test]
    fn an_empty_title_falls_back_to_shell_host_or_path() {
        use crate::settings::ShellSpec;

        let mut model = host();
        let profile = model.config.default_profile_name().to_owned();
        model.config.profile_mut(&profile).unwrap().shell = Some(ShellSpec {
            program: Some("/bin/zsh".into()),
            args: Vec::new(),
        });
        model.window_mut(0).unwrap().tabs[0].title.clear();
        assert_eq!(caption_for_test(&model, 0), "zsh", "the configured shell");

        let group = TabGroupId(7);
        model.window_mut(0).unwrap().tab_groups.push(TabGroup {
            id: group,
            label: "dev@box".to_owned(),
            collapsed: false,
            lost: false,
        });
        model.window_mut(0).unwrap().tabs[0].group = Some(group);
        assert_eq!(caption_for_test(&model, 0), "dev@box", "a session's host");

        model.window_mut(0).unwrap().tabs[0].group = None;
        model.config.profile_mut(&profile).unwrap().shell = None;
        model.config.profile_mut(&profile).unwrap().cwd = Some("/srv/app".into());
        assert_eq!(
            caption_for_test(&model, 0),
            "/srv/app",
            "the profile's path"
        );

        model.config.profile_mut(&profile).unwrap().cwd = None;
        assert_eq!(caption_for_test(&model, 0), "rune-term");
    }

    #[test]
    fn a_group_labels_its_tabs() {
        let mut model = host();
        let group = TabGroupId(1);
        model.window_mut(0).unwrap().tab_groups.push(TabGroup {
            id: group,
            label: "dev".to_owned(),
            collapsed: false,
            lost: false,
        });
        crate::tabs::open(&mut model, 0);
        model.window_mut(0).unwrap().tabs[1].group = Some(group);
        let mut rt = Runtime::new(model, view, (800.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let label = rect(&rt, "tab-group-dev");
        let tab = rect(&rt, "tab-1");
        assert!(label[0] < tab[0], "the group label comes first");
    }

    #[test]
    fn grouped_tabs_put_the_group_name_above_their_titles() {
        let mut model = host();
        model.config.settings.tab_style = crate::settings::TabStyle::Grouped;
        model.config.profile_mut("Default").unwrap().cwd = Some("/srv/app".into());
        let group = TabGroupId(1);
        model.window_mut(0).unwrap().tab_groups.push(TabGroup {
            id: group,
            label: "dev".to_owned(),
            collapsed: false,
            lost: false,
        });
        crate::tabs::open(&mut model, 0);
        model.window_mut(0).unwrap().tabs[1].group = Some(group);
        model.window_mut(0).unwrap().tabs[1].status = Some(crate::chrome::TabStatus {
            subtitle: "working · opencode".to_owned(),
            ..crate::chrome::TabStatus::default()
        });
        let mut rt = Runtime::new(model, view, (800.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let label = rect(&rt, "tab-group-dev");
        let frame = rect(&rt, "tab-group-frame-dev");
        let tab = rect(&rt, "tab-1");
        assert!(
            label[1] + label[3] <= tab[1] + 0.5,
            "label sits above the tab"
        );
        assert!((label[3] - GROUP_LABEL_H).abs() < 0.5);
        assert!((tab[3] - GROUP_TAB_H).abs() < 0.5);
        assert!(
            (frame[2] - tab[2]).abs() < 1.0,
            "the group frame spans only its tab: {} vs {}",
            frame[2],
            tab[2]
        );
        assert!(
            rt.find("tab-subtitle-1").is_some(),
            "grouped tabs keep subtitles"
        );
        assert!(
            rt.find("thin-caption-0").is_some(),
            "ungrouped tabs get a plain host @ cwd line"
        );
        assert!(rt.find("tab-group-frame-0").is_some());
    }

    /// The grouped style always shows the label row; only the tab row grows
    /// when a tab first has a subtitle that needs the taller layout.
    #[test]
    fn the_grouped_label_row_stays_and_the_tab_row_grows_with_a_subtitle() {
        let mut model = host();
        model.config.settings.tab_style = crate::settings::TabStyle::Grouped;
        model.window_mut(0).unwrap().tabs[0].title = "rune-term".into();
        crate::tabs::open(&mut model, 0);
        model.window_mut(0).unwrap().tabs[1].title = "opencode".into();
        let mut rt = Runtime::new(model, view, (900.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(0.0);
        assert!(
            rt.find("thin-caption-0").is_some(),
            "the label row shows while compact"
        );
        let tab = rect(&rt, "tab-1");
        assert!((tab[3] - tab_h()).abs() < 0.5, "compact height: {}", tab[3]);

        rt.update(|model, _| {
            model.window_mut(0).unwrap().tabs[1].status = Some(crate::chrome::TabStatus {
                subtitle: "working · opencode".to_owned(),
                ..crate::chrome::TabStatus::default()
            });
        });
        for _ in 0..100 {
            rt.frame(1.0 / 60.0);
        }
        let tab = rect(&rt, "tab-1");
        assert!(
            (tab[3] - GROUP_TAB_H).abs() < 0.5,
            "the tab took the taller row: {}",
            tab[3]
        );
    }

    #[test]
    fn the_group_label_drags_the_whole_group() {
        let mut model = host();
        model.config.settings.tab_style = crate::settings::TabStyle::Grouped;
        let group = TabGroupId(1);
        model.window_mut(0).unwrap().tab_groups.push(TabGroup {
            id: group,
            label: "dev".to_owned(),
            collapsed: false,
            lost: false,
        });
        crate::tabs::open(&mut model, 0);
        crate::tabs::open(&mut model, 0);
        model.window_mut(0).unwrap().tabs[1].group = Some(group);
        model.window_mut(0).unwrap().tabs[2].group = Some(group);
        model.window_mut(0).unwrap().tabs[1].status = Some(crate::chrome::TabStatus {
            subtitle: "working · opencode".to_owned(),
            ..crate::chrome::TabStatus::default()
        });
        let mut rt = Runtime::new(model, view, (900.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let [a, b, c] = order(&rt)[..] else {
            panic!("three tabs")
        };
        let label = rect(&rt, "tab-group-dev");
        let frame = rect(&rt, "tab-group-frame-dev");
        let first = rect(&rt, "tab-1");
        let second = rect(&rt, "tab-2");
        assert!(
            (frame[2] - first[2] - second[2] - STRIP_GAP).abs() < 2.0,
            "grouped tabs keep a gap: {} vs {} + {}",
            frame[2],
            first[2],
            second[2]
        );
        let x = label[0] + label[2] / 2.0;
        let y = label[1] + label[3] - 2.0;
        let travel = (rect(&rt, "tab-0")[2] + STRIP_GAP) * 1.2;
        rt.pointer_down(x, y);
        for step in 1..=4 {
            rt.pointer_move(x - travel * step as f32 / 4.0, y);
            rt.frame(0.0);
        }
        rt.pointer_up(x - travel, y);
        rt.frame(0.0);
        assert_eq!(
            order(&rt),
            [b, c, a],
            "dragging the label moves its tabs as one block"
        );
        assert_eq!(rt.state.tab(0, 0).expect("tab").group, Some(group));
        assert_eq!(rt.state.tab(0, 1).expect("tab").group, Some(group));
    }

    #[test]
    fn the_group_label_grabs_only_its_text() {
        let mut model = host();
        model.config.settings.tab_style = crate::settings::TabStyle::Grouped;
        let group = TabGroupId(1);
        model.window_mut(0).unwrap().tab_groups.push(TabGroup {
            id: group,
            label: "dev".to_owned(),
            collapsed: false,
            lost: false,
        });
        crate::tabs::open(&mut model, 0);
        crate::tabs::open(&mut model, 0);
        model.window_mut(0).unwrap().tabs[1].group = Some(group);
        model.window_mut(0).unwrap().tabs[2].group = Some(group);
        let mut rt = Runtime::new(model, view, (900.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(0.0);
        let label = rect(&rt, "tab-group-dev");
        let frame = rect(&rt, "tab-group-frame-dev");
        assert!(
            label[2] < frame[2] - 1.0,
            "the label is text-sized, not group-wide: {} vs {}",
            label[2],
            frame[2]
        );
    }

    #[test]
    fn a_collapsed_group_shows_the_selected_tab_only_and_takes_less_room() {
        let mut model = host();
        model.config.settings.tab_style = crate::settings::TabStyle::Grouped;
        let group = TabGroupId(1);
        model.window_mut(0).unwrap().tab_groups.push(TabGroup {
            id: group,
            label: "dev".to_owned(),
            collapsed: false,
            lost: false,
        });
        crate::tabs::open(&mut model, 0);
        crate::tabs::open(&mut model, 0);
        model.window_mut(0).unwrap().tabs[1].group = Some(group);
        model.window_mut(0).unwrap().tabs[2].group = Some(group);
        assert!(crate::tabs::select(&mut model, 0, 1));
        let mut rt = Runtime::new(model, view, (900.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let frame_w = |rt: &Runtime<Model>| {
            rt.elements()
                .into_iter()
                .rev()
                .find(|el| el.key.as_deref() == Some("tab-group-frame-dev") && !el.exiting)
                .expect("group frame")
                .rect[2]
        };
        let wide = frame_w(&rt);
        let label = rect(&rt, "tab-group-dev");
        let x = label[0] + label[2] / 2.0;
        let y = label[1] + label[3] - 2.0;
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        for _ in 0..100 {
            rt.frame(1.0 / 60.0);
        }
        assert!(
            rt.state
                .tab_group(0, TabGroupId(1))
                .expect("group")
                .collapsed
        );
        assert!(rt.find("tab-2").is_none(), "the unselected tab folds away");
        assert!(rt.find("tab-1").is_none(), "the selected tab folds too");
        assert!(rt.find("tab-dot-1").is_some(), "the dot card replaces it");
        assert!(rt.find("tab-group-collapsed-dev").is_some());
        let narrow = frame_w(&rt);
        assert!(
            narrow < wide,
            "the group takes less room: {narrow} vs {wide}"
        );
        let (x, y) = rt.find("tab-group-dev").expect("the label");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert!(
            !rt.state
                .tab_group(0, TabGroupId(1))
                .expect("group")
                .collapsed,
            "the label expands"
        );
        assert!(rt.find("tab-2").is_some(), "the fold returns");
    }

    #[test]
    fn a_collapsed_group_shows_the_count_and_hides_the_other_titles() {
        let mut model = host();
        model.config.settings.tab_style = crate::settings::TabStyle::Grouped;
        let group = TabGroupId(1);
        model.window_mut(0).unwrap().tab_groups.push(TabGroup {
            id: group,
            label: "dev".to_owned(),
            collapsed: true,
            lost: false,
        });
        for _ in 0..4 {
            crate::tabs::open(&mut model, 0);
        }
        for tab in model.window_mut(0).unwrap().tabs.iter_mut().skip(1).take(4) {
            tab.status = Some(crate::chrome::TabStatus {
                subtitle: "working · opencode".to_owned(),
                ..crate::chrome::TabStatus::default()
            });
            tab.group = Some(group);
        }
        assert!(crate::tabs::select(&mut model, 0, 3));
        let mut rt = Runtime::new(model, view, (1000.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        for index in 1..=4 {
            assert!(
                rt.find(&format!("tab-{index}")).is_none(),
                "tab {index} folds away"
            );
            assert!(
                rt.find(&format!("tab-dot-{index}")).is_some(),
                "tab {index} shows as a dot"
            );
        }
        assert!(rt.find("tab-group-dev").is_some(), "the label stays");
        assert!(
            rt.find("tab-group-collapsed-caption-dev").is_some(),
            "the card names the tab it speaks for"
        );
    }

    /// The active tab's box, title and subtitle draw at the same sizes as
    /// an inactive neighbor's: only color and border differ.
    #[test]
    fn the_active_tab_matches_the_others_in_size() {
        let mut model = host();
        model.config.settings.tab_style = crate::settings::TabStyle::Grouped;
        while model.window(0).unwrap().tabs.len() < 3 {
            crate::tabs::open(&mut model, 0);
        }
        for (index, subtitle) in [(0usize, "idle · opencode"), (1, "done · maki")] {
            model.window_mut(0).unwrap().tabs[index].status = Some(TabStatus {
                subtitle: subtitle.to_owned(),
                ..TabStatus::default()
            });
        }
        let mut rt = Runtime::new(model, view, (1400.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        // Widths follow the flex share; heights must not.
        let height = |key: &str| rt.find(key).expect(key).1;
        let active_box = height("tab-0");
        let idle_box = height("tab-1");
        assert_eq!(active_box, idle_box, "tab box heights differ");
        assert_eq!(
            height("tab-label-0"),
            height("tab-label-1"),
            "title heights differ"
        );
        assert_eq!(
            height("tab-subtitle-0"),
            height("tab-subtitle-1"),
            "subtitle heights differ"
        );
    }

    #[test]
    fn a_thin_collapsed_group_of_three_dots_into_two_columns() {
        let mut model = host();
        model.config.settings.tab_style = crate::settings::TabStyle::Grouped;
        let group = TabGroupId(1);
        model.window_mut(0).unwrap().tab_groups.push(TabGroup {
            id: group,
            label: "dev".to_owned(),
            collapsed: true,
            lost: false,
        });
        for _ in 0..3 {
            crate::tabs::open(&mut model, 0);
        }
        for tab in model.window_mut(0).unwrap().tabs.iter_mut().skip(1).take(3) {
            tab.group = Some(group);
        }
        let mut rt = Runtime::new(model, view, (1000.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        for index in 1..=3 {
            assert!(rt.find(&format!("tab-dot-{index}")).is_some());
        }
        assert!(rt.find("tab-group-collapsed-dev").is_some());
    }

    #[test]
    fn a_collapsed_group_caps_its_dots_at_five_with_a_counter() {
        let mut model = host();
        model.config.settings.tab_style = crate::settings::TabStyle::Grouped;
        let group = TabGroupId(1);
        model.window_mut(0).unwrap().tab_groups.push(TabGroup {
            id: group,
            label: "dev".to_owned(),
            collapsed: true,
            lost: false,
        });
        for _ in 0..6 {
            crate::tabs::open(&mut model, 0);
        }
        for tab in model.window_mut(0).unwrap().tabs.iter_mut().skip(1).take(6) {
            tab.group = Some(group);
        }
        let mut rt = Runtime::new(model, view, (1000.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        for index in 1..=5 {
            assert!(rt.find(&format!("tab-dot-{index}")).is_some());
        }
        assert!(
            rt.find("tab-dot-6").is_none(),
            "the sixth tab is the counter, not a dot"
        );
    }

    #[test]
    fn a_group_can_move_past_a_plain_tab_on_either_side() {
        let mut model = host();
        model.config.settings.tab_style = crate::settings::TabStyle::Grouped;
        let group = TabGroupId(1);
        model.window_mut(0).unwrap().tab_groups.push(TabGroup {
            id: group,
            label: "dev".to_owned(),
            collapsed: false,
            lost: false,
        });
        for _ in 0..3 {
            crate::tabs::open(&mut model, 0);
        }
        model.window_mut(0).unwrap().tabs[1].status = Some(crate::chrome::TabStatus {
            subtitle: "working · opencode".to_owned(),
            ..crate::chrome::TabStatus::default()
        });
        model.window_mut(0).unwrap().tabs[1].group = Some(group);
        model.window_mut(0).unwrap().tabs[2].group = Some(group);
        let mut rt = Runtime::new(model, view, (1100.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let [a, b, c, d] = order(&rt)[..] else {
            panic!("four tabs")
        };
        let label = rect(&rt, "tab-group-dev");
        let x = label[0] + label[2] / 2.0;
        let y = label[1] + label[3] - 2.0;
        let travel = (rect(&rt, "tab-0")[2] + STRIP_GAP) * 1.5;
        rt.pointer_down(x, y);
        for step in 1..=4 {
            rt.pointer_move(x + travel * step as f32 / 4.0, y);
            rt.frame(0.0);
        }
        rt.pointer_up(x + travel, y);
        rt.frame(0.0);
        assert_eq!(
            order(&rt),
            [a, d, b, c],
            "the group crosses a tab after it as one block"
        );
    }

    fn order(rt: &Runtime<Model>) -> Vec<term_vt::SurfaceId> {
        rt.state
            .window(0)
            .unwrap()
            .tabs
            .iter()
            .map(|tab| crate::tabs::surface_of(tab).unwrap())
            .collect()
    }

    fn drag(rt: &mut Runtime<Model>, key: &str, dx: f32) {
        let (x, y) = rt.find(key).expect(key);
        rt.pointer_down(x, y);
        for step in 1..=4 {
            rt.pointer_move(x + dx * step as f32 / 4.0, y);
            rt.frame(0.0);
        }
        rt.pointer_up(x + dx, y);
        rt.frame(0.0);
    }

    fn click(rt: &mut Runtime<Model>, key: &str) {
        let (x, y) = rt.find(key).expect(key);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
    }

    /// A strip whose collapsed group has a mux, so detaching it shows. `group_last`
    /// puts the group after the loose tab, where dragging its card cannot reorder it.
    fn attached_collapsed_group(group_last: bool) -> Runtime<Model> {
        let mut model = host();
        model.config.settings.tab_style = crate::settings::TabStyle::Grouped;
        let (group, _rx) = crate::mux::attach_by_hand(&mut model);
        crate::tabs::open(&mut model, 0);
        crate::tabs::open(&mut model, 0);
        let window = model.window_mut(0).expect("a window");
        window
            .tab_groups
            .iter_mut()
            .find(|entry| entry.id == group)
            .expect("the group")
            .collapsed = true;
        for tab in &mut window.tabs[..2] {
            tab.group = Some(group);
            tab.window = Some(0);
        }
        if group_last {
            window.tabs.rotate_left(2);
        }
        let mut rt = Runtime::new(model, view, (900.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(0.0);
        rt
    }

    /// The detach cross ran: it takes the group and its tabs away.
    fn assert_detached(rt: &Runtime<Model>) {
        let window = rt.state.window(0).expect("a window");
        assert!(window.tab_groups.is_empty(), "the group is still there");
        assert!(
            window.tabs.iter().all(|tab| tab.group.is_none()),
            "its tabs are still there"
        );
    }

    /// A drop, then a click on detach: the click runs.
    #[test]
    fn a_click_after_a_tab_drop_detaches_the_group() {
        let mut rt = attached_collapsed_group(false);
        drag(&mut rt, "tab-2", 20.0);
        click(&mut rt, "tab-group-detach-tmux");
        assert_detached(&rt);
    }

    /// A cancelled drag leaves no press behind: the next click runs.
    #[test]
    fn a_click_after_a_cancelled_tab_drag_detaches_the_group() {
        let mut rt = attached_collapsed_group(false);
        let (x, y) = rt.find("tab-2").expect("tab 2");
        rt.pointer_down(x, y);
        for step in 1..=4 {
            rt.pointer_move(x + 20.0 * step as f32 / 4.0, y);
            rt.frame(0.0);
        }
        rt.cancel_pointer();
        rt.frame(0.0);
        click(&mut rt, "tab-group-detach-tmux");
        assert_detached(&rt);
    }

    /// Releasing over a pane is no press on the strip: the next click runs.
    #[test]
    fn a_release_over_a_pane_does_not_swallow_the_next_tab_click() {
        let mut rt = attached_collapsed_group(false);
        let (x, y) = rt.find("tab-2").expect("tab 2");
        rt.pointer_down(x, y);
        for step in 1..=4 {
            rt.pointer_move(x + 20.0 * step as f32 / 4.0, y);
            rt.frame(0.0);
        }
        rt.pointer_up(x + 20.0, y + 200.0);
        rt.frame(0.0);
        click(&mut rt, "tab-group-detach-tmux");
        assert_detached(&rt);
    }

    /// A drop on the detach cross arms no press to take: the click runs.
    #[test]
    fn a_drop_on_the_detach_button_does_not_swallow_its_click() {
        let mut rt = attached_collapsed_group(true);
        let (x, y) = rt.find("tab-group-detach-tmux").expect("detach");
        let card = rect(&rt, "tab-group-collapsed-tmux");
        let (cx, cy) = (card[0] + card[2] / 2.0, card[1] + card[3] / 2.0);
        rt.pointer_down(cx, cy);
        for step in 1..=4 {
            rt.pointer_move(
                cx + (x - cx) * step as f32 / 4.0,
                cy + (y - cy) * step as f32 / 4.0,
            );
            rt.frame(0.0);
        }
        rt.pointer_up(x, y);
        rt.frame(0.0);
        click(&mut rt, "tab-group-detach-tmux");
        assert_detached(&rt);
    }

    #[test]
    fn a_dropped_tab_lands_past_the_neighbours_it_half_covered() {
        assert_eq!(crate::tabs::landing(&[100.0, 40.0, 100.0], 0, 30.0), 1);
        assert_eq!(crate::tabs::landing(&[100.0, 40.0, 100.0], 0, 19.0), 0);
        assert_eq!(crate::tabs::landing(&[100.0, 40.0, 100.0], 0, 500.0), 2);
        assert_eq!(crate::tabs::landing(&[100.0, 40.0, 100.0], 2, -71.0), 1);
    }

    #[test]
    fn dragging_a_tab_reorders_the_strip_and_a_click_still_selects() {
        let mut model = host();
        crate::tabs::open(&mut model, 0);
        crate::tabs::open(&mut model, 0);
        let mut rt = Runtime::new(model, view, (900.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let [a, b, c] = order(&rt)[..] else {
            panic!("three tabs")
        };
        let travel = (rect(&rt, "tab-0")[2] + STRIP_GAP) * 1.2;
        drag(&mut rt, "tab-0", travel);
        assert_eq!(order(&rt), [b, a, c]);
        assert_eq!(rt.state.active(0), 2, "the selected tab stays selected");
        let (x, y) = rt.find("tab-0").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert_eq!(rt.state.active(0), 0);
        assert_eq!(order(&rt), [b, a, c]);
    }

    #[test]
    fn a_group_moves_as_one_and_its_tabs_stay_inside_it() {
        let mut model = host();
        let group = TabGroupId(1);
        model.window_mut(0).unwrap().tab_groups.push(TabGroup {
            id: group,
            label: "dev".to_owned(),
            collapsed: false,
            lost: false,
        });
        crate::tabs::open(&mut model, 0);
        crate::tabs::open(&mut model, 0);
        model.window_mut(0).unwrap().tabs[1].group = Some(group);
        model.window_mut(0).unwrap().tabs[2].group = Some(group);
        let mut rt = Runtime::new(model, view, (900.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(0.0);
        let [a, b, c] = order(&rt)[..] else {
            panic!("three tabs")
        };
        let pitch = rect(&rt, "tab-0")[2] + STRIP_GAP;
        drag(&mut rt, "tab-2", -pitch * 4.0);
        assert_eq!(
            order(&rt),
            [a, c, b],
            "the tab stops at its group's first place"
        );
        drag(&mut rt, "tab-group-dev", -pitch);
        assert_eq!(order(&rt), [c, b, a], "the label takes its tabs along");
        assert_eq!(rt.state.tab(0, 0).expect("tab").group, Some(group));
        assert_eq!(rt.state.tab(0, 1).expect("tab").group, Some(group));
    }

    #[test]
    fn the_vertical_tab_panel_toggles_selects_and_closes() {
        let mut model = host();
        crate::tabs::open(&mut model, 0);
        crate::tabs::open(&mut model, 0);
        assert_eq!(model.active(0), 2);
        let mut rt = Runtime::new(model, view, (800.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert!(
            rt.find("vertical-tabs-content").is_none(),
            "closed at first"
        );
        let (x, y) = rt.find("tab-vertical-toggle").expect("the caret");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        rt.frame(0.0);
        assert!(
            rt.find("vertical-tabs-content").is_some(),
            "the caret opens it"
        );
        // A press on a row selects that tab and closes the panel.
        let (x, y) = rt.find("vertical-tab-0").expect("the first row");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        rt.frame(0.0);
        assert_eq!(rt.state.active(0), 0, "the row selected its tab");
        assert!(
            !rt.state.window(0).unwrap().vertical_tabs_open,
            "selecting closes the panel"
        );
        // The row's close button closes the tab, not the panel.
        let (x, y) = rt.find("tab-vertical-toggle").expect("the caret");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        rt.frame(0.0);
        let tabs = rt.state.window(0).unwrap().tabs.len();
        let (x, y) = rt.find("vertical-tab-close-1").expect("the second row's x");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert_eq!(rt.state.window(0).unwrap().tabs.len(), tabs - 1);
        assert!(
            rt.state.window(0).unwrap().vertical_tabs_open,
            "the panel stays"
        );
    }

    /// The list scrolls in what the search field leaves: its rows start below
    /// the field and end inside the popover, however many tabs there are.
    #[test]
    fn the_vertical_list_keeps_clear_of_the_search_field() {
        let mut model = host();
        for n in 0..30 {
            crate::tabs::open(&mut model, 0);
            let index = model.window(0).unwrap().tabs.len() - 1;
            model.window_mut(0).unwrap().tabs[index].title = format!("tab number {n}");
        }
        let mut rt = Runtime::new(model, view, (800.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let (x, y) = rt.find("tab-vertical-toggle").expect("the caret");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        rt.frame(0.0);
        let field = rect(&rt, "vertical-tabs-search");
        let content = rect(&rt, "vertical-tabs-content");
        let scroll = rect(&rt, "scroll");
        assert!(
            scroll[1] >= field[1] + field[3] - 0.5,
            "the list starts under the field: list top {}, field bottom {}",
            scroll[1],
            field[1] + field[3]
        );
        assert!(
            scroll[1] + scroll[3] <= content[1] + content[3] + 0.5,
            "the list ends inside the popover: list bottom {}, popover bottom {}",
            scroll[1] + scroll[3],
            content[1] + content[3]
        );
    }

    /// Typing in the panel's field filters the rows by title and caption;
    /// clearing it brings them all back, and a query that matches nothing
    /// says so.
    #[test]
    fn the_vertical_search_filters_the_rows() {
        let mut model = host();
        crate::tabs::open(&mut model, 0);
        crate::tabs::open(&mut model, 0);
        let titles = ["alpha shell", "beta editor", "gamma build"];
        for title in titles {
            crate::tabs::open(&mut model, 0);
            let index = model.window(0).unwrap().tabs.len() - 1;
            model.window_mut(0).unwrap().tabs[index].title = title.to_owned();
        }
        let mut rt = Runtime::new(model, view, (800.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let (x, y) = rt.find("tab-vertical-toggle").expect("the caret");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        rt.frame(0.0);
        assert!(rt.find("vertical-tabs-search").is_some(), "the field is drawn");
        for index in 0..4 {
            assert!(
                rt.find(&format!("vertical-tab-{index}")).is_some(),
                "row {index}"
            );
        }
        // Type "beta" into the field.
        let (x, y) = rt.find("vertical-tabs-search").expect("the field");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        for c in "beta".chars() {
            rt.key(rune::KeyEvent {
                key: rune::Key::Text(c.to_string()),
                mods: rune::Mods::default(),
            });
        }
        rt.frame(0.0);
        // A filter rebuilds the rows, so the surviving row is read by its
        // accessible label, and the close buttons say how many are left.
        let labels: Vec<String> = rt
            .elements()
            .into_iter()
            .filter_map(|el| el.label)
            .filter(|label| {
                label == "beta editor" || label == "alpha shell" || label == "gamma build"
            })
            .collect();
        assert_eq!(labels, ["beta editor"], "only beta matches");
        // A query that matches nothing says so.
        for c in "zzz".chars() {
            rt.key(rune::KeyEvent {
                key: rune::Key::Text(c.to_string()),
                mods: rune::Mods::default(),
            });
        }
        rt.frame(0.0);
        assert!(
            rt.find("vertical-tabs-empty").is_some(),
            "the empty message"
        );
    }

    /// Picking a tab from the vertical list also brings its tab back into
    /// the strip's view, however far the strip had scrolled.
    #[test]
    fn a_vertical_pick_reveals_its_tab_in_the_strip() {
        let mut model = host();
        for n in 0..14 {
            crate::tabs::open(&mut model, 0);
            let index = model.window(0).unwrap().tabs.len() - 1;
            model.window_mut(0).unwrap().tabs[index].title = format!("tab with a long title {n}");
        }
        // The last tab is active; select the first so the strip scrolls to it.
        assert!(crate::tabs::select(&mut model, 0, 0));
        let mut rt = Runtime::new(model, view, (700.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(0.0);
        let (x, y) = rt.find("tab-vertical-toggle").expect("the caret");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        rt.frame(0.0);
        let (x, y) = rt.find("vertical-tab-0").expect("the first row");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        rt.frame(0.0);
        assert_eq!(rt.state.active(0), 0, "the row of tab 0 selected it");
        // The reveal animates the strip's scroll; let it settle.
        for _ in 0..240 {
            rt.frame(1.0 / 60.0);
        }
        let strip = rt.presented("tabs").expect("the tab row").0;
        let tab = rect(&rt, "tab-0");
        assert!(
            tab[0] >= strip[0] - 0.5 && tab[0] + tab[2] <= strip[0] + strip[2] + 0.5,
            "the picked tab is in the strip's view: tab {tab:?}, viewport {strip:?}"
        );
    }

    #[test]
    fn the_name_prompt_takes_the_typed_name_and_cancel_drops_it() {
        let mut model = host();
        crate::mux::ask_name(
            &mut model,
            0,
            crate::mux::Target::local(crate::mux::Program::Tmux),
        );
        let mut rt = Runtime::new(model, view, (800.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert!(rt.find("session-name").is_some(), "the field is drawn");
        let mut focused = None;
        rt.update(|_, tx| focused = tx.focused().map(str::to_owned));
        // The focusable node is the TextInput's inner one, keyed `input`.
        assert_eq!(focused.as_deref(), Some("input"), "the field takes focus");
        rt.key(rune::KeyEvent {
            key: rune::Key::Text("work".into()),
            mods: rune::Mods::default(),
        });
        rt.frame(0.0);
        assert_eq!(rt.state.window(0).unwrap().name_prompt.as_ref().unwrap().edit.text, "work");
        let (x, y) = rt.find("cancel-name-session").expect("the cancel button");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert!(rt.state.window(0).unwrap().name_prompt.is_none());
        assert!(rt.state.muxes.is_empty(), "cancel starts nothing");
    }

    #[test]
    fn the_name_prompt_takes_focus_back() {
        let mut model = host();
        crate::mux::ask_name(
            &mut model,
            0,
            crate::mux::Target::local(crate::mux::Program::Tmux),
        );
        let mut rt = Runtime::new(model, view, (800.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        // Leave the field, then come back to it with a click.
        rt.key(rune::KeyEvent {
            key: rune::Key::Tab,
            mods: rune::Mods::default(),
        });
        rt.frame(0.0);
        let (x, y) = rt.find("session-name").expect("the field");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        rt.key(rune::KeyEvent {
            key: rune::Key::Text("back".into()),
            mods: rune::Mods::default(),
        });
        rt.frame(0.0);
        assert_eq!(
            rt.state.window(0).unwrap().name_prompt.as_ref().unwrap().edit.text,
            "back",
            "a click returns focus to the field"
        );
    }

    #[test]
    fn a_tab_with_a_status_draws_its_activity_dot() {
        let mut model = host();
        let surface = crate::tabs::surface_of(&model.window(0).unwrap().tabs[0]).expect("surface");
        model.window_mut(0).unwrap().tabs[0].status = Some(TabStatus {
            subtitle: "working".to_owned(),
            indicator: "working".to_owned(),
            color: Some(0x00_FF_00),
            detail: String::new(),
            ..TabStatus::default()
        });
        let status = model.window(0).unwrap().tabs[0]
            .status
            .clone()
            .expect("status");
        model.pane_program.entry(surface).or_default().status = Some(status);
        model.window_mut(0).unwrap().tabs[0].mru = Some(surface);
        let mut rt = Runtime::new(model, view, (800.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert!(rt.find("tab-pane-0-a").is_some(), "the pane dot is drawn");
        let (x, y) = rt.find("tab-subtitle-0").expect("the subtitle");
        let (tx, ty) = rt.find("tab-label-0").expect("the title");
        assert!(y > ty, "the subtitle sits under the title: {y} vs {ty}");
        assert_eq!(x, tx, "both lines share the tab's text column");
    }

    #[test]
    fn each_split_pane_gets_a_dot_and_the_followed_one_is_larger() {
        use crate::split::Axis;
        let mut model = host();
        assert!(crate::chrome_view::split_focused(
            &mut model,
            0,
            Axis::Horizontal
        ));
        let surfaces = crate::tabs::surfaces_of(&model.window(0).unwrap().tabs[0].root);
        assert_eq!(surfaces.len(), 2);
        model.window_mut(0).unwrap().tabs[0].mru = Some(surfaces[0]);
        model.pane_program.entry(surfaces[0]).or_default().status = Some(TabStatus {
            color: Some(0x00_FF_00),
            ..TabStatus::default()
        });
        let mut rt = Runtime::new(model, view, (800.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let rect_of = |key: &str| {
            rt.elements()
                .into_iter()
                .find(|el| el.key.as_deref() == Some(key))
                .expect(key)
                .rect
        };
        // The slot is one size for every pane; the dot inside it is what
        // grows for the followed one.
        // The dot is the anonymous child of the slot: a short dot leaves part
        // of the 8 point slot empty, the followed pane's fills it.
        let dot_of = |key: &str| {
            let slot = rect_of(key);
            rt.elements()
                .into_iter()
                .filter(|el| {
                    el.key.is_none()
                        && el.rect[0] >= slot[0] - 0.5
                        && el.rect[1] >= slot[1] - 0.5
                        && el.rect[1] + el.rect[3] <= slot[1] + slot[3] + 0.5
                        && el.rect[2] <= slot[2] + 0.5
                        && el.rect[2] >= 4.0
                })
                .map(|el| el.rect[2])
                .fold(0.0, f32::max)
        };
        let a = rect_of("tab-pane-0-a");
        let b = rect_of("tab-pane-0-b");
        assert_eq!(a[2], 8.0, "the followed pane's dot fills its slot");
        assert!(
            dot_of("tab-pane-0-b") < 8.0,
            "a short dot leaves the slot's edge: {}",
            dot_of("tab-pane-0-b")
        );
        assert!(a[1] < b[1], "two dots stack vertically: {a:?} vs {b:?}");
        // A small dot centers in its 8pt slot; the followed one fills it.
        assert!((a[0] - b[0]).abs() < 2.0, "one column: {a:?} vs {b:?}");
    }

    #[test]
    fn four_panes_put_their_dots_in_two_columns() {
        use crate::split::Axis;
        let mut model = host();
        assert!(crate::chrome_view::split_focused(
            &mut model,
            0,
            Axis::Horizontal
        ));
        assert!(crate::chrome_view::split_focused(
            &mut model,
            0,
            Axis::Vertical
        ));
        assert!(crate::chrome_view::split_focused(
            &mut model,
            0,
            Axis::Horizontal
        ));
        let mut rt = Runtime::new(model, view, (800.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let rect_of = |key: &str| {
            rt.elements()
                .into_iter()
                .find(|el| el.key.as_deref() == Some(key))
                .expect(key)
                .rect
        };
        let a = rect_of("tab-pane-0-a");
        let b = rect_of("tab-pane-0-b");
        let c = rect_of("tab-pane-0-c");
        let d = rect_of("tab-pane-0-d");
        assert!(
            a[1] < b[1] && c[1] < d[1],
            "two rows: {a:?} {b:?} {c:?} {d:?}"
        );
        assert!(
            (a[0] - b[0]).abs() < 0.5 && (c[0] - d[0]).abs() < 0.5,
            "two columns: {a:?} {b:?} {c:?} {d:?}"
        );
        assert!(a[0] < c[0], "first column is leftmost");
    }

    #[test]
    fn a_status_tab_offers_its_title_subtitle_and_detail_in_the_tooltip() {
        let mut model = host();
        model.window_mut(0).unwrap().tabs[0].title = "A long session title".to_owned();
        model.window_mut(0).unwrap().tabs[0].status = Some(TabStatus {
            subtitle: "working · opencode".to_owned(),
            indicator: "working".to_owned(),
            color: None,
            detail: "reading files".to_owned(),
            ..TabStatus::default()
        });
        let mut rt = Runtime::new(model, view, (800.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let help = rt
            .elements()
            .into_iter()
            .find(|el| el.key.as_deref() == Some("tab-label-0"))
            .expect("title")
            .help
            .expect("tooltip");
        assert_eq!(help.matches('\n').count(), 2, "three rows: {help:?}");
        assert!(help.contains("A long session title"));
        assert!(help.contains("working · opencode"));
        assert!(help.contains("reading files"));
    }

    #[test]
    fn a_status_line_asks_for_more_width() {
        let mut model = host();
        model.window_mut(0).unwrap().tabs[0].status = Some(TabStatus {
            subtitle: "working on a long task".to_owned(),
            ..TabStatus::default()
        });
        crate::tabs::open(&mut model, 0);
        {
            let window = model.window(0).unwrap();
            assert!(
                tab_desired(&model, &window, 0) > tab_desired(&model, &window, 1),
                "the detailed style counts the subtitle"
            );
        }
        model.config.settings.tab_style = crate::settings::TabStyle::Compact;
        let window = model.window(0).unwrap();
        assert!(
            tab_desired(&model, &window, 0) <= tab_desired(&model, &window, 1),
            "compact ignores the subtitle"
        );
    }

    #[test]
    fn many_tabs_scroll_instead_of_shrinking_past_the_minimum() {
        let mut model = host();
        for _ in 0..12 {
            crate::tabs::open(&mut model, 0);
        }
        let mut rt = Runtime::new(model, view, (600.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0);
        let elements = rt.elements();
        let widths: Vec<f32> = (0..13)
            .map(|index| {
                elements
                    .iter()
                    .find(|el| el.key.as_deref() == Some(&format!("tab-{index}")))
                    .expect("tab")
                    .rect[2]
            })
            .collect();
        assert!(
            widths.iter().all(|w| *w >= TAB_MIN - 0.5),
            "no tab shrinks below the minimum: {widths:?}"
        );
        let total: f32 = widths.iter().sum::<f32>() + STRIP_GAP * (widths.len() - 1) as f32;
        assert!(
            total > 600.0,
            "the strip scrolls instead of squeezing: {total}"
        );
    }

    #[test]
    fn the_detailed_band_is_wanted_only_while_a_tab_has_a_subtitle() {
        use crate::settings::TabStyle;
        let mut model = host();
        assert!(!wants_detailed(&model, 0), "a quiet window starts thin");
        model.window_mut(0).unwrap().tabs[0].status = Some(TabStatus {
            subtitle: "working".to_owned(),
            ..TabStatus::default()
        });
        assert!(wants_detailed(&model, 0));
        model.config.settings.tab_style = TabStyle::Compact;
        assert!(!wants_detailed(&model, 0), "compact never grows");
        model.config.settings.tab_style = TabStyle::Detailed;
        model.window_mut(0).unwrap().tabs[0]
            .status
            .as_mut()
            .unwrap()
            .subtitle
            .clear();
        assert!(
            !wants_detailed(&model, 0),
            "a status with no subtitle is one line"
        );
    }

    #[test]
    fn a_compact_tab_keeps_the_thin_band_and_hides_the_subtitle() {
        let mut model = host();
        model.config.settings.tab_style = crate::settings::TabStyle::Compact;
        model.window_mut(0).unwrap().tabs[0].status = Some(TabStatus {
            subtitle: "working".to_owned(),
            indicator: "working".to_owned(),
            color: Some(0xFF_95_00),
            detail: String::new(),
            ..TabStatus::default()
        });
        let mut rt = Runtime::new(model, view, (800.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert!(rt.find("tab-subtitle-0").is_none(), "one line only");
        let tab = rt
            .elements()
            .into_iter()
            .find(|el| el.key.as_deref() == Some("tab-0"))
            .expect("tab");
        assert!(
            (tab.rect[3] - tab_box_height(TITLEBAR_H)).abs() < 0.5,
            "tab height {}",
            tab.rect[3]
        );
    }

    #[test]
    fn a_notice_shows_until_its_close_button() {
        let mut model = host();
        model.window_mut(0).unwrap().notices.push(Notice {
            title: "Lost tmux on thalia".to_owned(),
            detail: "ssh: Could not resolve hostname thalia".to_owned(),
            source: None,
            group: None,
            retry: None,
        });
        let mut rt = Runtime::new(model, view, (800.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert!(rt.find("notice-0").is_some(), "the notice is drawn");
        let (x, y) = rt.find("close").expect("the close button");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert!(rt.state.window(0).unwrap().notices.is_empty());
    }

    #[test]
    fn a_lost_session_notice_offers_reconnect_and_dismisses_on_it() {
        let mut model = host();
        model.window_mut(0).unwrap().notices.push(Notice {
            title: "Lost testing-rune-term@thalia".to_owned(),
            detail: "client_loop: send disconnect: Broken pipe".to_owned(),
            source: None,
            group: Some(TabGroupId(7)),
            retry: None,
        });
        let mut rt = Runtime::new(model, view, (800.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let [x, y, _, h] = rect(&rt, "actions");
        rt.pointer_down(x + 43.0, y + h * 0.5);
        rt.pointer_up(x + 43.0, y + h * 0.5);
        rt.frame(0.0);
        assert!(rt.state.window(0).unwrap().notices.is_empty(), "the act dismisses the toast");
    }

    #[test]
    fn a_failed_open_notice_offers_try_again() {
        let mut model = host();
        model.window_mut(0).unwrap().notices.push(Notice {
            title: "Could not open tmux on thalia".to_owned(),
            detail: "ssh: connect to host thalia port 22: Connection refused".to_owned(),
            source: None,
            group: None,
            retry: Some(Retry {
                target: crate::mux::Target::local(crate::mux::Program::Tmux),
                args: vec!["-C".to_owned(), "new-session".to_owned()],
                profile: None,
                transport: crate::settings::Transport::Ssh,
            }),
        });
        let mut rt = Runtime::new(model, view, (800.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert!(rt.find("actions").is_some(), "the act row is there");
        assert!(
            rt.elements()
                .iter()
                .any(|el| el.text.as_deref() == Some("Try again")),
            "the act says what it does"
        );
    }

    #[test]
    fn an_ordinary_notice_offers_no_reconnect() {
        let mut model = host();
        model.window_mut(0).unwrap().notices.push(Notice {
            title: "Image too large to paste".to_owned(),
            detail: "detail".to_owned(),
            source: None,
            group: None,
            retry: None,
        });
        let mut rt = Runtime::new(model, view, (800.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert!(rt.find("actions").is_none(), "no act row without a group");
        let (x, y) = rt.find("notice-0").expect("the toast");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert_eq!(rt.state.window(0).unwrap().notices.len(), 1, "the toast itself does nothing");
    }

    #[test]
    fn several_notices_show_together_and_close_by_their_own_button() {
        let mut model = host();
        for title in ["First", "Second"] {
            model.window_mut(0).unwrap().notices.push(Notice {
                title: title.to_owned(),
                detail: "detail".to_owned(),
                group: None,
                retry: None,
                source: None,
            });
        }
        let mut rt = Runtime::new(model, view, (800.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert!(rt.find("notice-0").is_some());
        assert!(rt.find("notice-1").is_some());
        let (x, y) = rt.find("close").expect("the first close button");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert_eq!(rt.state.window(0).unwrap().notices.len(), 1);
        assert_eq!(rt.state.window(0).unwrap().notices[0].title, "Second");
    }

    #[test]
    fn clicking_a_notice_reveals_its_pane() {
        let mut model = host();
        crate::tabs::open(&mut model, 0);
        let surface = crate::tabs::surface_of(&model.window(0).unwrap().tabs[1])
            .expect("second tab's surface");
        crate::tabs::select(&mut model, 0, 0);
        model.window_mut(0).unwrap().notices.push(Notice {
            title: "From the other tab".to_owned(),
            detail: "detail".to_owned(),
            source: Some(surface),
            group: None,
            retry: None,
        });
        let mut rt = Runtime::new(model, view, (800.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert_eq!(rt.state.active(0), 0);
        let (x, y) = rt.find("notice-0").expect("the toast");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert_eq!(
            rt.state.active(0),
            1,
            "the click selects the originating tab"
        );
        assert!(rt.state.window(0).unwrap().notices.is_empty(), "the toast is dismissed");
    }

    #[test]
    fn closing_a_notice_does_not_reveal_its_pane() {
        let mut model = host();
        crate::tabs::open(&mut model, 0);
        let surface = crate::tabs::surface_of(&model.window(0).unwrap().tabs[1])
            .expect("second tab's surface");
        crate::tabs::select(&mut model, 0, 0);
        model.window_mut(0).unwrap().notices.push(Notice {
            title: "From the other tab".to_owned(),
            detail: "detail".to_owned(),
            source: Some(surface),
            group: None,
            retry: None,
        });
        let mut rt = Runtime::new(model, view, (800.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let (x, y) = rt.find("close").expect("the close button");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert_eq!(
            rt.state.active(0),
            0,
            "dismissing is not a jump to the pane"
        );
        assert!(rt.state.window(0).unwrap().notices.is_empty());
    }

    #[test]
    fn a_close_that_would_end_a_program_waits_for_close_or_cancel() {
        use crate::closing::answered;
        let mut model = host();
        crate::tabs::open(&mut model, 0);
        let mut rt = Runtime::new(model, view, (800.0, 500.0), Env::new(true, 1.0));
        let running = || vec!["vim".to_owned()];
        rt.update(|model, tx| {
            let close = crate::closing::tab(model, 0, 1).unwrap();
            model.window_mut(0).unwrap().closing =
                Some(crate::closing::PendingClose::Asking(close));
            answered(model, 0, close, running(), tx);
        });
        rt.frame(0.0);
        assert_eq!(rt.state.window(0).unwrap().tabs.len(), 2, "it asks first");
        let (x, y) = rt.find("cancel-close").expect("the dialog");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert!(rt.state.window(0).unwrap().closing.is_none());
        assert_eq!(rt.state.window(0).unwrap().tabs.len(), 2, "Cancel keeps it");
        rt.update(|model, tx| {
            let close = crate::closing::tab(model, 0, 1).unwrap();
            model.window_mut(0).unwrap().closing =
                Some(crate::closing::PendingClose::Asking(close));
            answered(model, 0, close, running(), tx);
        });
        rt.frame(0.0);
        let (x, y) = rt.find("confirm-close").expect("the dialog");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert_eq!(rt.state.window(0).unwrap().tabs.len(), 1, "Close closes it");
    }

    #[test]
    fn a_pressed_group_collapses_to_its_label_and_selected_tab() {
        let mut model = host();
        let group = TabGroupId(1);
        model.window_mut(0).unwrap().tab_groups.push(TabGroup {
            id: group,
            label: "dev".to_owned(),
            collapsed: false,
            lost: false,
        });
        crate::tabs::open(&mut model, 0);
        crate::tabs::open(&mut model, 0);
        model.window_mut(0).unwrap().tabs[1].group = Some(group);
        model.window_mut(0).unwrap().tabs[2].group = Some(group);
        assert_eq!(model.active(0), 2);
        let mut rt = Runtime::new(model, view, (800.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let press = |rt: &mut Runtime<Model>| {
            let (x, y) = rt.find("tab-group-dev").expect("the label");
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.0);
        };
        press(&mut rt);
        assert!(
            rt.state
                .tab_group(0, TabGroupId(1))
                .expect("group")
                .collapsed
        );
        assert!(rt.find("tab-0").is_some(), "a tab outside the group stays");
        assert!(
            rt.find("tab-1").is_none(),
            "the group's other tab folds away"
        );
        assert!(
            rt.find("tab-2").is_some(),
            "the selected tab stays on screen"
        );
        press(&mut rt);
        assert!(rt.find("tab-1").is_some());

        // A real click travels a point or two between down and up.
        let (x, y) = rt.find("tab-group-dev").expect("the label");
        rt.pointer_down(x, y);
        rt.pointer_move(x + 1.0, y);
        rt.pointer_up(x + 1.0, y);
        rt.frame(0.0);
        assert!(
            rt.state
                .tab_group(0, TabGroupId(1))
                .expect("group")
                .collapsed,
            "a click that jitters still collapses"
        );
    }

    #[test]
    fn the_edge_of_a_tab_selects_it() {
        let mut model = host();
        crate::tabs::open(&mut model, 0);
        let mut rt = Runtime::new(model, view, (800.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert_eq!(rt.state.active(0), 1);
        let tab = rect(&rt, "tab-0");
        let x = tab[0] + 2.0;
        let y = tab[1] + tab[3] - 2.0;
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert_eq!(rt.state.active(0), 0);
    }
}
