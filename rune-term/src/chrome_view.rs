//! One effect and one surface per leaf. A single leaf fills the window.
//! A split gives each leaf an explicit size from the cell tree.

use std::mem;
use std::path::{Path, PathBuf};

use rune::{col, effect, row, Cx, Drag, El, Phase, Tx};
use rune_term_core::hyperlink::HoverLink;

use crate::app;
use crate::chrome::{self, Leaf, LeafId, Node, PANE_MARK};
use crate::delegate;
use crate::ime;
use crate::model::Model;
use crate::pane_input;
use crate::resize::{self, GridMetrics, ResizeRequest};
use crate::scrollback;
use crate::search;
use crate::split::Axis;
use crate::theme::Palette;

pub fn area(model: &Model, window: crate::model::WindowId, cx: &mut Cx<Model>) -> El {
    let scale = cx.env().scale;
    let active = model.active_tab(window);
    let root = active.as_ref().map(|tab| &tab.root);
    // A pane that leaves must not fade over the shell that replaced it, and a
    // split's leaves take their new sizes at once.
    let pane = match root {
        Some(Node::Split { .. }) => split_area(model, window, scale),
        _ => single(model, window, scale),
    }
    .instant_changes();
    search::mount(model, window, pane)
}

/// Each pane on screen: its effect mark and the surface it shows. A lone leaf
/// is the one pane at [`PANE_MARK`], showing the selected shell.
pub fn visible(model: &Model, window: crate::model::WindowId) -> Vec<(u32, term_vt::SurfaceId)> {
    let active = model.active_tab(window);
    let Some(root @ Node::Split { .. }) = active.as_ref().map(|tab| &tab.root) else {
        return model
            .terminal
            .primary(window as u64)
            .map(|host| vec![(PANE_MARK, host.surface.id())])
            .unwrap_or_default();
    };
    let mut panes = Vec::new();
    crate::tabs::walk(root, &mut |leaf| panes.push((leaf.mark, leaf.surface)));
    panes
}

/// The surface created at startup belongs to the one leaf.
pub fn attach_initial(model: &mut Model, window: crate::model::WindowId, id: term_vt::SurfaceId) {
    let active = model.active(window);
    let Some(tab) = model
        .window_mut(window)
        .and_then(|w| w.tabs.get_mut(active))
    else {
        return;
    };
    if let Node::Leaf(leaf) = &mut tab.root {
        leaf.surface = id;
    }
}

/// Split the focused leaf. The new leaf is the right or bottom one, and takes focus.
pub fn split_focused(model: &mut Model, window: crate::model::WindowId, axis: Axis) -> bool {
    let active = model.active(window);
    let Some(focused) = model
        .window(window)
        .and_then(|w| w.tabs.get(active))
        .map(|t| t.focused)
    else {
        return false;
    };
    adopt_host_size(model, window, focused);
    // Globally unique ids: a per-tab max would reuse ids another tab
    // already has, and everything from focus to the tab menu resolves
    // leaves by id across tabs.
    let (leaf_n, mark_n) = crate::tabs::next_ids(model);
    let new_id = LeafId(leaf_n);
    let new_mark = mark_n;
    let other = Leaf {
        id: new_id,
        surface: 0,
        mark: new_mark,
        cols: 1,
        rows: 1,
    };
    let Some(tab) = model
        .window_mut(window)
        .and_then(|w| w.tabs.get_mut(active))
    else {
        return false;
    };
    let root = mem::replace(&mut tab.root, lone(new_id));
    let root = match split_at(root, focused, axis, other) {
        Ok(root) => root,
        Err(root) => {
            tab.root = root;
            return false;
        }
    };
    tab.root = root;
    let Some((cols, rows, mark)) = leaf_shape(&tab.root, new_id) else {
        return false;
    };
    let profile = tab.profile.clone();
    let cwd = crate::tabs::inherited_cwd(model, window);
    let surface = delegate::open_host(
        model,
        mark,
        cols,
        rows,
        Some(profile.as_str()),
        cwd.as_deref(),
    );
    if let Some(tab) = model
        .window_mut(window)
        .and_then(|w| w.tabs.get_mut(active))
    {
        if let Some(leaf) = find_leaf_mut(&mut tab.root, new_id) {
            leaf.surface = surface;
        }
        tab.focused = new_id;
    }
    true
}

/// Focus the leaf drawn with effect `mark` in the selected tab, as a press on it does.
pub fn focus_mark(model: &mut Model, window: crate::model::WindowId, mark: u32, tx: &mut Tx) {
    let tab = model.active_tab(window);
    let Some(tab) = tab.as_ref() else {
        return;
    };
    let mut id = None;
    crate::tabs::walk(&tab.root, &mut |leaf| {
        if leaf.mark == mark {
            id = Some(leaf.id);
        }
    });
    if let Some(id) = id {
        focus_leaf(model, window, id, tx);
    }
}

/// Returns whether focus moved. Also focuses the pane element in Rune.
pub fn focus_leaf(
    model: &mut Model,
    window: crate::model::WindowId,
    id: LeafId,
    tx: &mut Tx,
) -> bool {
    let active = model.active(window);
    let Some(mark) = model
        .window(window)
        .and_then(|w| w.tabs.get(active))
        .and_then(|tab| leaf_mark(&tab.root, id))
    else {
        return false;
    };
    let (moved, surface) = {
        let Some(tab) = model
            .window_mut(window)
            .and_then(|w| w.tabs.get_mut(active))
        else {
            return false;
        };
        if !contains(&tab.root, id) {
            return false;
        }
        let moved = tab.focused != id;
        tab.focused = id;
        (moved, leaf_surface(&tab.root, id))
    };
    if let Some(surface) = surface.filter(|sid| *sid != 0) {
        model.terminal.show(window as u64, surface);
        if moved {
            crate::tabs::follow_pane(model, surface);
            crate::tabs::refresh_status(model, surface);
        }
    }
    tx.focus(format!("pane-{mark}"), false);
    moved
}

fn leaf_mark(node: &Node, id: LeafId) -> Option<u32> {
    match node {
        Node::Leaf(leaf) if leaf.id == id => Some(leaf.mark),
        Node::Leaf(_) => None,
        Node::Split { left, right, .. } => leaf_mark(left, id).or_else(|| leaf_mark(right, id)),
    }
}

/// One key for every tab's lone pane. A key per tab would remount the pane on a
/// switch, and the old one would fade out over the new shell on the same slot.
pub const SINGLE_PANE: &str = "pane";

fn link_address(link: &HoverLink, cell_px: (u16, u16), scale: f32, p: &Palette) -> El {
    let shown = if link.uri.len() > 80 {
        format!("{}…", &link.uri[..link.uri.floor_char_boundary(79)])
    } else {
        link.uri.clone()
    };
    let Some(span) = link.hovered() else {
        return rune::el();
    };
    let rect = rune_term_core::ime::caret_rect(
        (
            u16::try_from(span.start).unwrap_or(0),
            u16::try_from(span.line).unwrap_or(0),
        ),
        cell_px,
        scale,
        crate::resize::CONTENT_MARGIN_PT,
    );
    rune::el()
        .key("link-address")
        .absolute(rect.x, rect.y + rect.h)
        .pl(6.0)
        .pr(6.0)
        .pt(2.0)
        .pb(2.0)
        .radius(4.0)
        .fill(crate::theme::linear(p.tab_bg))
        .border(1.0, crate::theme::linear(p.active_border))
        .child(rune::text(shown).color(crate::chrome::text_color(p)))
}

fn single(model: &Model, _window: crate::model::WindowId, scale: f32) -> El {
    let hover_active = model.terminal.focus_primary().is_some_and(|host| {
        host.hover_link.is_some()
            && crate::hyperlink::open_mods(rune_term_core::input::host_modifiers(
                model.terminal.held_mods(),
            ))
    });
    let mut pane = effect(PANE_MARK)
        .key(SINGLE_PANE)
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .focusable(true)
        // The cursor shows focus, as in a text field. Rune's default ring
        // would frame the whole pane in the system accent colour.
        .no_focus_ring()
        .on_layout_tx(move |model: &mut Model, rect, tx: &mut Tx| {
            app::on_pane_layout(model, (rect[2], rect[3]), scale, tx);
        });
    if hover_active {
        pane = pane.cursor(rune::Cursor::Pointer);
    }
    let window = model.terminal.focus_window();
    let cell_px = model.terminal.primary_cell_px(window);
    let address = if hover_active {
        model
            .terminal
            .hover_for_render(window)
            .map(|link| link_address(&link, cell_px, scale, &model.palette))
    } else {
        None
    };
    let mut area = col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .child(ime::mount_caret(
            wire(pane, scrollback::SHOWN_PANE, scale),
            model.terminal.cursor_cell(),
            cell_px,
            scale,
            ime::option_as_alt(model),
        ))
        .child(scrollback::column(scrollback::SHOWN_PANE).pin(
            None,
            Some(0.0),
            Some(0.0),
            Some(0.0),
        ));
    if let Some(address) = address {
        area = area.child(address);
    }
    area
}

fn split_area(model: &Model, window: crate::model::WindowId, scale: f32) -> El {
    let active = model.active_tab(window);
    let Some(root) = active.as_ref().map(|tab| &tab.root) else {
        return single(model, window, scale);
    };
    let cell = model.cell_points;
    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .on_layout_tx(move |model: &mut Model, rect, tx: &mut Tx| {
            layout_tree(model, window, (rect[2], rect[3]), scale, tx);
        })
        .child(nodes(root, &mut Vec::new(), model, window, scale, cell))
}

/// `path` leads from the root to `node`: `true` is a right or bottom child.
fn nodes(
    node: &Node,
    path: &mut Vec<bool>,
    model: &Model,
    window: crate::model::WindowId,
    scale: f32,
    cell: (f32, f32),
) -> El {
    let (axis, left, right) = match node {
        Node::Leaf(leaf) => return leaf_el(leaf, model, window, scale, cell),
        Node::Split { axis, left, right } => (axis, left, right),
    };
    let bar = divider(
        *axis,
        path.clone(),
        window,
        scale,
        cell,
        model.palette.as_ref(),
    );
    path.push(false);
    let first = nodes(left, path, model, window, scale, cell);
    path.pop();
    path.push(true);
    let second = nodes(right, path, model, window, scale, cell);
    path.pop();
    let (cols, rows) = node_cells(node);
    // Full width or height would be the parent split's, not this one's.
    let split = match axis {
        Axis::Horizontal => row(),
        Axis::Vertical => col(),
    }
    .w(span(cols, cell.0, scale))
    .h(span(rows, cell.1, scale));
    split.child(first).child(bar).child(second)
}

fn leaf_el(
    leaf: &Leaf,
    model: &Model,
    window: crate::model::WindowId,
    scale: f32,
    cell: (f32, f32),
) -> El {
    let surface = leaf.surface;
    let id = leaf.id;
    let mark = leaf.mark;
    let hover_active = model.terminal.by_mark(mark).is_some_and(|host| {
        host.hover_link.is_some()
            && crate::hyperlink::open_mods(rune_term_core::input::host_modifiers(
                model.terminal.held_mods(),
            ))
    });
    let mut pane = effect(mark)
        .key(format!("pane-{mark}"))
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .focusable(true)
        // The cursor shows focus, as in a text field.
        .no_focus_ring()
        .on_layout_tx(move |model: &mut Model, rect, tx: &mut Tx| {
            layout_leaf(model, surface, (rect[2], rect[3]), scale, tx);
        })
        .on_press(move |model: &mut Model, tx: &mut Tx| {
            if !focus_leaf(model, window, id, tx) {
                tx.live_only();
            }
        });
    if hover_active {
        pane = pane.cursor(rune::Cursor::Pointer);
    }
    let tab = model.active_tab(window);
    let focused = tab.as_ref().is_some_and(|tab| tab.focused == id);
    let split = tab.is_some_and(|tab| matches!(tab.root, crate::chrome::Node::Split { .. }));
    let cursor_cell = if focused {
        model.terminal.cursor_cell()
    } else {
        (0, 0)
    };
    let cell_px = model
        .terminal
        .get(surface)
        .map(|host| host.cell_px)
        .unwrap_or((0, 0));
    let mut pane = col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .child(ime::mount_caret(
            wire(pane, mark, scale),
            cursor_cell,
            cell_px,
            scale,
            ime::option_as_alt(model),
        ))
        .child(scrollback::column(mark).pin(None, Some(0.0), Some(0.0), Some(0.0)));
    if hover_active {
        if let Some(link) = model
            .terminal
            .by_mark(mark)
            .and_then(|host| host.hover_link.clone())
        {
            pane = pane.child(link_address(&link, cell_px, scale, &model.palette));
        }
    }
    if focused && split {
        pane = pane.child(
            rune::el()
                .key(format!("pane-focus-{mark}"))
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .border(1.0, crate::theme::linear(model.palette.active_border))
                .a11y_hidden(),
        );
    }
    row()
        .w(span(leaf.cols, cell.0, scale))
        .h(span(leaf.rows, cell.1, scale))
        .child(pane)
}

fn wire(pane: El, mark: u32, scale: f32) -> El {
    pane.on_physical_input(move |model, event, tx| {
        pane_input::on_physical_mark(model, mark, event, tx)
    })
    .on_wheel(move |model, event, tx| pane_input::on_wheel_mark(model, mark, event, scale, tx))
    .pointer_buttons([rune::PointerButton::Middle])
    .on_drag(move |model, drag, tx| pane_input::on_drag_mark(model, mark, drag, scale, tx))
    .on_secondary_press_local(move |model, point, tx| {
        pane_input::on_secondary_mark(model, mark, point, scale, tx)
    })
    .on_pointer_move_local(move |model, point, tx| {
        pane_input::on_pointer_move_mark(model, mark, point, scale, tx)
    })
    .on_drop_files(move |model, files, tx| dropped(model, mark, files, tx))
}

/// Files dropped from another app go in as their paths, pasted at the pane
/// they landed on, as iTerm2 does.
fn dropped(model: &mut Model, mark: u32, files: &[PathBuf], tx: &mut Tx) {
    // The lone pane is wired with the shown-pane sentinel; paste wants its mark.
    let mark = if mark == scrollback::SHOWN_PANE {
        model.terminal.focus_primary().map_or(mark, |host| host.mark)
    } else {
        mark
    };
    let text = files
        .iter()
        .map(|path| shell_word(path))
        .collect::<Vec<_>>()
        .join(" ");
    crate::selection::on_paste_to(model, mark, &text, tx);
}

/// A path as one shell word: bare when it is plain, quoted when it is not.
fn shell_word(path: &Path) -> String {
    let text = path.to_string_lossy();
    let safe = |ch: char| {
        ch.is_alphanumeric() || matches!(ch, '/' | '.' | '-' | '_' | ':' | '+' | '@')
    };
    if text.chars().all(safe) {
        return text.into_owned();
    }
    // Double quotes are the one form cmd and PowerShell share: PowerShell
    // still reads $ and ` inside them, cmd %NAME%, and no escape suits both.
    if cfg!(windows) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

/// One cell between two children, drawn as a hairline down its middle. The
/// whole cell takes the drag, which moves the split by whole cells.
fn divider(
    axis: Axis,
    path: Vec<bool>,
    window: crate::model::WindowId,
    scale: f32,
    cell: (f32, f32),
    palette: &crate::theme::Palette,
) -> El {
    let key: String = path
        .iter()
        .map(|right| if *right { 'r' } else { 'l' })
        .collect();
    let line = rune::el().fill(chrome::tab(palette));
    let gap = rune::el()
        .key(format!("divider-{key}"))
        .fill(chrome::slot(palette))
        .center()
        .on_drag(move |model: &mut Model, drag: &mut Drag, tx: &mut Tx| {
            drag_divider(model, window, &path, drag, tx);
        });
    match axis {
        Axis::Horizontal => gap
            .w(resize::content_points(1, cell.0, scale))
            .h_full()
            .cursor(rune::Cursor::ResizeColumn)
            .child(line.w(1.0).h_full()),
        Axis::Vertical => gap
            .h(resize::content_points(1, cell.1, scale))
            .w_full()
            .cursor(rune::Cursor::ResizeRow)
            .child(line.h(1.0).w_full()),
    }
}

/// The press records the cells on the divider's left or top. The travel since
/// then, in whole cells, sets them. tmux owns its windows' layout: a tmux
/// pane is resized there, and the tree follows the layout tmux reports.
fn drag_divider(
    model: &mut Model,
    window: crate::model::WindowId,
    path: &[bool],
    drag: &mut Drag,
    tx: &mut Tx,
) {
    let tab = model.active_tab(window);
    let Some(tab) = tab.as_ref() else {
        return;
    };
    let Some((axis, cells, surface)) = crate::split::divider(&tab.root, path) else {
        return;
    };
    if drag.phase == Phase::Down {
        drag.data = f32::from(cells);
        return;
    }
    let (travel, pitch) = match axis {
        Axis::Horizontal => (drag.dx, model.cell_points.0),
        Axis::Vertical => (drag.dy, model.cell_points.1),
    };
    let target = (drag.data + (travel / pitch).round()).clamp(0.0, f32::from(u16::MAX)) as u16;
    if target == cells {
        tx.live_only();
        return;
    }
    if crate::mux::resize(model, window, surface, axis, target) {
        tx.live_only();
        return;
    }
    let active = model.active(window);
    if let Some(tab) = model
        .window_mut(window)
        .and_then(|w| w.tabs.get_mut(active))
    {
        tab.root = crate::split::move_divider(tab.root.clone(), path, target);
    }
}

/// `apply` subtracts the content margin, so the element holds the grid plus
/// that margin. The next floor then returns this leaf's cell count.
fn span(cells: u16, cell_points: f32, scale: f32) -> f32 {
    resize::content_points(cells, cell_points, scale) + resize::CONTENT_MARGIN_PT * 2.0
}

fn layout_tree(
    model: &mut Model,
    window: crate::model::WindowId,
    slot: (f32, f32),
    scale: f32,
    tx: &mut Tx,
) {
    if !(slot.0 > 0.0 && slot.1 > 0.0 && scale.is_finite() && scale > 0.0) {
        tx.live_only();
        return;
    }
    let cell_points = model.cell_points;
    let active = model.active(window);
    let Some(tab) = model
        .window_mut(window)
        .and_then(|w| w.tabs.get_mut(active))
    else {
        tx.live_only();
        return;
    };
    let (cols, rows) = node_cells(&tab.root);
    let effect = resize::apply(ResizeRequest::Layout {
        slot_points: slot,
        scale,
        cell_points,
        current: GridMetrics {
            cols,
            rows,
            cell_px: (0, 0),
        },
    });
    let basis = match tab.fit.take() {
        Some((basis, fitted)) if fitted == tab.root => basis,
        _ => tab.root.clone(),
    };
    let next = crate::split::scale(&basis, effect.cols, effect.rows);
    let changed = next != tab.root;
    tab.root = next.clone();
    tab.fit = Some((basis, next));
    let group = tab.group.filter(|_| tab.window.is_some());
    if !changed {
        tx.live_only();
    }
    if let Some(group) = group {
        crate::mux::fill(model, group, (effect.cols, effect.rows));
    }
}

fn layout_leaf(
    model: &mut Model,
    surface: term_vt::SurfaceId,
    slot: (f32, f32),
    scale: f32,
    tx: &mut Tx,
) {
    let cell_points = model.cell_points;
    let remote = crate::mux::owns(model, surface);
    let Some(host) = model.terminal.get_mut(surface) else {
        tx.live_only();
        return;
    };
    let mut effect = resize::apply(ResizeRequest::Layout {
        slot_points: slot,
        scale,
        cell_points,
        current: GridMetrics {
            cols: host.cols,
            rows: host.rows,
            cell_px: host.cell_px,
        },
    });
    if effect.resize_surface {
        host.cols = effect.cols;
        host.rows = effect.rows;
        host.cell_px = effect.cell_px;
    }
    effect.resize_surface &= !remote;
    app::perform_resize(tx, host, effect);
}

#[cfg_attr(any(not(test), feature = "pty"), allow(dead_code))]
fn adopt_host_size(model: &mut Model, window: crate::model::WindowId, id: LeafId) {
    let active = model.active(window);
    let Some(surface) = model
        .window(window)
        .and_then(|w| w.tabs.get(active))
        .and_then(|tab| leaf_surface(&tab.root, id))
    else {
        return;
    };
    let Some(host) = model.terminal.get(surface) else {
        return;
    };
    if host.cols == 0 || host.rows == 0 {
        return;
    }
    let (cols, rows) = (host.cols, host.rows);
    let Some(tab) = model
        .window_mut(window)
        .and_then(|w| w.tabs.get_mut(active))
    else {
        return;
    };
    if let Some(leaf) = find_leaf_mut(&mut tab.root, id) {
        leaf.cols = cols;
        leaf.rows = rows;
    }
}

/// Same sum as the split tree: a divider costs one cell.
pub(crate) fn node_cells(node: &Node) -> (u16, u16) {
    match node {
        Node::Leaf(leaf) => (leaf.cols, leaf.rows),
        Node::Split {
            axis: Axis::Horizontal,
            left,
            right,
        } => {
            let (left_cols, left_rows) = node_cells(left);
            let (right_cols, right_rows) = node_cells(right);
            (
                left_cols.saturating_add(1).saturating_add(right_cols),
                left_rows.max(right_rows),
            )
        }
        Node::Split {
            axis: Axis::Vertical,
            left,
            right,
        } => {
            let (left_cols, left_rows) = node_cells(left);
            let (right_cols, right_rows) = node_cells(right);
            (
                left_cols.max(right_cols),
                left_rows.saturating_add(1).saturating_add(right_rows),
            )
        }
    }
}

#[cfg_attr(any(not(test), feature = "pty"), allow(dead_code))]
fn split_at(node: Node, id: LeafId, axis: Axis, other: Leaf) -> Result<Node, Node> {
    match node {
        Node::Leaf(leaf) if leaf.id == id => {
            let fits = match axis {
                Axis::Horizontal => leaf.cols >= 3,
                Axis::Vertical => leaf.rows >= 3,
            };
            if !fits {
                return Err(Node::Leaf(leaf));
            }
            Ok(Node::Leaf(leaf)
                .split(axis, other)
                .expect("the leaf has room for a divider"))
        }
        Node::Leaf(leaf) => Err(Node::Leaf(leaf)),
        Node::Split {
            axis: parent,
            left,
            right,
        } => {
            if contains(&left, id) {
                match split_at(*left, id, axis, other) {
                    Ok(left) => Ok(Node::Split {
                        axis: parent,
                        left: Box::new(left),
                        right,
                    }),
                    Err(left) => Err(Node::Split {
                        axis: parent,
                        left: Box::new(left),
                        right,
                    }),
                }
            } else if contains(&right, id) {
                match split_at(*right, id, axis, other) {
                    Ok(right) => Ok(Node::Split {
                        axis: parent,
                        left,
                        right: Box::new(right),
                    }),
                    Err(right) => Err(Node::Split {
                        axis: parent,
                        left,
                        right: Box::new(right),
                    }),
                }
            } else {
                Err(Node::Split {
                    axis: parent,
                    left,
                    right,
                })
            }
        }
    }
}

fn contains(node: &Node, id: LeafId) -> bool {
    match node {
        Node::Leaf(leaf) => leaf.id == id,
        Node::Split { left, right, .. } => contains(left, id) || contains(right, id),
    }
}

#[cfg_attr(any(not(test), feature = "pty"), allow(dead_code))]
fn find_leaf_mut(node: &mut Node, id: LeafId) -> Option<&mut Leaf> {
    match node {
        Node::Leaf(leaf) if leaf.id == id => Some(leaf),
        Node::Leaf(_) => None,
        Node::Split { left, right, .. } => {
            find_leaf_mut(left, id).or_else(|| find_leaf_mut(right, id))
        }
    }
}

#[cfg_attr(any(not(test), feature = "pty"), allow(dead_code))]
fn leaf_shape(node: &Node, id: LeafId) -> Option<(u16, u16, u32)> {
    match node {
        Node::Leaf(leaf) if leaf.id == id => Some((leaf.cols, leaf.rows, leaf.mark)),
        Node::Leaf(_) => None,
        Node::Split { left, right, .. } => leaf_shape(left, id).or_else(|| leaf_shape(right, id)),
    }
}

#[cfg_attr(any(not(test), feature = "pty"), allow(dead_code))]
fn leaf_surface(node: &Node, id: LeafId) -> Option<term_vt::SurfaceId> {
    match node {
        Node::Leaf(leaf) if leaf.id == id => Some(leaf.surface),
        Node::Leaf(_) => None,
        Node::Split { left, right, .. } => {
            leaf_surface(left, id).or_else(|| leaf_surface(right, id))
        }
    }
}

#[cfg_attr(any(not(test), feature = "pty"), allow(dead_code))]
fn lone(id: LeafId) -> Node {
    Node::Leaf(Leaf {
        id,
        surface: 0,
        mark: 0,
        cols: 1,
        rows: 1,
    })
}

#[cfg(all(test, not(feature = "pty")))]
mod tests {
    use super::*;
    use crate::delegate;
    use crate::model;
    use std::sync::atomic::Ordering;

    fn host() -> Model {
        let mut model = model::init();
        delegate::setup(&mut model, std::sync::Arc::new(|| {}));
        model
    }

    fn leaves(node: &Node) -> Vec<&Leaf> {
        match node {
            Node::Leaf(leaf) => vec![leaf],
            Node::Split { left, right, .. } => {
                let mut all = leaves(left);
                all.extend(leaves(right));
                all
            }
        }
    }

    #[test]
    fn a_split_does_not_reuse_a_leaf_id_another_tab_has() {
        // Tab A opens with leaf 1, tab B with leaf 2. A split used to take
        // the per-tab max + 1 and land on 2, colliding with B; everything
        // that resolves a leaf by id across tabs, like the tab menu, then
        // found the wrong tab.
        let mut model = host();
        assert!(crate::tabs::open(&mut model, 0));
        assert!(crate::tabs::select(&mut model, 0, 0));
        assert!(split_focused(&mut model, 0, Axis::Horizontal));
        let mut ids: Vec<u32> = model
            .window(0)
            .unwrap()
            .tabs
            .iter()
            .flat_map(|tab| leaves(&tab.root))
            .map(|leaf| leaf.id.0)
            .collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 3, "leaf ids {ids:?}");
    }

    #[test]
    fn a_split_keeps_one_cell_for_the_divider_and_isolates_damage() {
        let mut model = host();
        assert_eq!(model.terminal.len(), 1);
        let first = model.window(0).unwrap().tabs[0].root.clone();
        let Node::Leaf(original) = first else {
            panic!("the first tab is one leaf");
        };
        assert_ne!(original.surface, 0);

        assert!(split_focused(&mut model, 0, Axis::Horizontal));
        assert_eq!(model.terminal.len(), 2);
        let (
            left_cols,
            right_cols,
            left_rows,
            right_rows,
            total,
            left_surface,
            right_surface,
            left_mark,
            right_mark,
            right_id,
        ) = {
            let tab = &model.window(0).unwrap().tabs[0];
            let Node::Split {
                axis: Axis::Horizontal,
                left,
                right,
            } = &tab.root
            else {
                panic!("the tab is a horizontal split");
            };
            let left = leaves(left);
            let right = leaves(right);
            assert_eq!(left.len(), 1);
            assert_eq!(right.len(), 1);
            (
                left[0].cols,
                right[0].cols,
                left[0].rows,
                right[0].rows,
                node_cells(&tab.root),
                left[0].surface,
                right[0].surface,
                left[0].mark,
                right[0].mark,
                right[0].id,
            )
        };
        assert_eq!(left_cols, 40);
        assert_eq!(right_cols, 39);
        assert_eq!(left_rows, 24);
        assert_eq!(right_rows, 24);
        assert_eq!(total, (80, 24));
        assert_ne!(left_surface, right_surface);
        assert_ne!(left_mark, right_mark);

        assert_eq!(
            model.window(0).unwrap().tabs[0].focused,
            right_id,
            "the new pane has focus"
        );
        assert!(!focus_leaf(
            &mut model,
            0,
            right_id,
            &mut rune::Tx::default()
        ));
        {
            let host = model.terminal.get_mut(left_surface).unwrap();
            host.surface.inject_output(b"only-a\r\n");
            host.frame_flag.store(true, Ordering::Release);
        }
        assert!(model
            .terminal
            .get(left_surface)
            .unwrap()
            .frame_flag
            .load(Ordering::Acquire));
        assert!(!model
            .terminal
            .get(right_surface)
            .unwrap()
            .frame_flag
            .load(Ordering::Acquire));
    }

    #[test]
    fn the_focused_split_pane_draws_a_frame() {
        let mut model = host();
        assert!(split_focused(&mut model, 0, Axis::Horizontal));
        let focused = model.window(0).unwrap().tabs[0].focused;
        let mark = leaves(&model.window(0).unwrap().tabs[0].root)
            .into_iter()
            .find(|leaf| leaf.id == focused)
            .expect("focused leaf")
            .mark;
        let mut rt = rune::Runtime::new(
            model,
            crate::chrome::view,
            (800.0, 500.0),
            rune::Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert!(
            rt.find(&format!("pane-focus-{mark}")).is_some(),
            "only the focused split pane is framed"
        );
    }

    #[test]
    fn switching_local_panes_resets_the_title_and_subtitle() {
        let mut model = host();
        assert!(split_focused(&mut model, 0, Axis::Horizontal));
        let first = model.tab(0, 0).expect("the first tab");
        let old = first.focused;
        let other = leaves(&first.root)
            .into_iter()
            .find(|leaf| leaf.id != old)
            .expect("the other pane");
        let other_id = other.id;
        let other_surface = other.surface;
        model.window_mut(0).unwrap().tabs[0].title = "old title".to_owned();
        model.window_mut(0).unwrap().tabs[0].status = Some(crate::chrome::TabStatus {
            subtitle: "old status".to_owned(),
            ..crate::chrome::TabStatus::default()
        });
        model.terminal.get_mut(other_surface).unwrap().title = "new title".to_owned();

        assert!(focus_leaf(
            &mut model,
            0,
            other_id,
            &mut rune::Tx::default()
        ));
        assert_eq!(
            model.window(0).unwrap().tabs[0].status,
            None,
            "the old pane's status is dropped"
        );
        assert_eq!(model.window(0).unwrap().tabs[0].title, "new title");

        // Back to the pane that has no title of its own: the tab must not
        // keep showing the one it left.
        model.terminal.get_mut(other_surface).unwrap().title.clear();
        let old_id = leaves(&model.window(0).unwrap().tabs[0].root)
            .into_iter()
            .find(|leaf| leaf.id != other_id)
            .expect("the first pane")
            .id;
        assert!(focus_leaf(&mut model, 0, old_id, &mut rune::Tx::default()));
        assert_eq!(
            model.window(0).unwrap().tabs[0].title,
            "rune-term",
            "the title follows the pane, not the one it left"
        );
    }

    #[test]
    fn dragging_a_divider_moves_it_by_whole_cells() {
        let mut model = host();
        assert!(split_focused(&mut model, 0, Axis::Horizontal));
        let mut rt = rune::Runtime::new(
            model,
            crate::chrome::view,
            (800.0, 500.0),
            rune::Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(0.0);
        let before = leaves(&rt.state.window(0).unwrap().tabs[0].root)[0].cols;
        let total = node_cells(&rt.state.window(0).unwrap().tabs[0].root);
        let bar = rt.presented("divider-").expect("the divider is drawn").0;
        let (x, y) = (bar[0] + bar[2] / 2.0, bar[1] + bar[3] / 2.0);
        let pitch = rt.state.cell_points.0;
        rt.pointer_down(x, y);
        rt.pointer_move(x + pitch * 5.2, y);
        rt.pointer_up(x + pitch * 5.2, y);
        rt.frame(0.0);
        assert_eq!(
            leaves(&rt.state.window(0).unwrap().tabs[0].root)[0].cols,
            before + 5
        );
        assert_eq!(node_cells(&rt.state.window(0).unwrap().tabs[0].root), total);
    }

    #[test]
    fn a_window_resized_a_cell_at_a_time_keeps_the_split_proportion() {
        let mut model = host();
        assert!(split_focused(&mut model, 0, Axis::Horizontal));
        let size = (800.0, 500.0);
        let mut rt =
            rune::Runtime::new(model, crate::chrome::view, size, rune::Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(0.0);
        let bar = rt.presented("divider-").expect("the divider is drawn").0;
        let (x, y) = (bar[0] + bar[2] / 2.0, bar[1] + bar[3] / 2.0);
        let pitch = rt.state.cell_points.0;
        rt.pointer_down(x, y);
        rt.pointer_move(x - pitch * 20.2, y);
        rt.pointer_up(x - pitch * 20.2, y);
        rt.frame(0.0);
        let sides = |rt: &rune::Runtime<Model>| {
            let tab = rt.state.tab(0, 0).expect("the first tab");
            let leaves = leaves(&tab.root);
            (leaves[0].cols, leaves[1].cols)
        };
        // The drag keeps the tree's width; a resize first fits it to the window.
        for width in [size.0 + pitch, size.0] {
            rt.set_viewport((width, size.1), 1.0);
            rt.frame(0.0);
        }
        let before = sides(&rt);
        for step in 1..=40 {
            rt.set_viewport((size.0 + pitch * step as f32, size.1), 1.0);
            rt.frame(0.0);
        }
        let (left, right) = sides(&rt);
        let share = f32::from(before.0) / f32::from(before.0 + before.1);
        let grown = f32::from(left + right) * share;
        assert!(
            (f32::from(left) - grown).abs() <= 1.0,
            "{before:?} grew to {:?}",
            (left, right)
        );
        for step in (0..40).rev() {
            rt.set_viewport((size.0 + pitch * step as f32, size.1), 1.0);
            rt.frame(0.0);
        }
        assert_eq!(sides(&rt), before);
    }

    #[test]
    fn a_right_click_focuses_the_pane_under_it() {
        let mut model = host();
        assert!(split_focused(&mut model, 0, Axis::Horizontal));
        let mut rt = rune::Runtime::new(
            model,
            crate::chrome::view,
            (800.0, 500.0),
            rune::Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(0.0);
        let [left, right] =
            [0, 1].map(|at| leaves(&rt.state.window(0).unwrap().tabs[0].root)[at].clone());
        assert_eq!(rt.state.window(0).unwrap().tabs[0].focused, right.id);
        let rect = rt
            .presented(&format!("pane-{}", left.mark))
            .expect("the left pane")
            .0;
        let (x, y) = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        rt.secondary_down(x, y);
        rt.secondary_up(x, y);
        rt.frame(0.0);
        assert_eq!(rt.state.window(0).unwrap().tabs[0].focused, left.id);
    }

    #[test]
    fn closing_a_pane_gives_its_cells_to_a_split_beside_it() {
        let mut model = host();
        assert!(split_focused(&mut model, 0, Axis::Horizontal));
        assert!(split_focused(&mut model, 0, Axis::Vertical));
        let mut rt = rune::Runtime::new(
            model,
            crate::chrome::view,
            (800.0, 500.0),
            rune::Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(0.0);
        let whole = node_cells(&rt.state.window(0).unwrap().tabs[0].root);
        let left = leaves(&rt.state.window(0).unwrap().tabs[0].root)[0].id;
        rt.update(|model, tx| {
            focus_leaf(model, 0, left, tx);
            crate::tabs::close_pane(model, 0, tx);
        });
        rt.frame(0.0);
        rt.frame(0.0);
        let tab = rt.state.tab(0, 0).expect("the first tab");
        let rest = leaves(&tab.root);
        assert_eq!(rest.len(), 2);
        assert!(
            rest.iter().all(|leaf| leaf.cols == whole.0),
            "{whole:?} left {:?}",
            rest.iter()
                .map(|leaf| (leaf.cols, leaf.rows))
                .collect::<Vec<_>>()
        );
        for leaf in rest {
            let host = rt.state.terminal.get(leaf.surface).unwrap();
            assert_eq!(
                (host.cols, host.rows),
                (leaf.cols, leaf.rows),
                "the shell's grid follows"
            );
        }
    }

    #[test]
    fn switching_between_a_split_tab_and_a_lone_pane_leaves_no_pane_behind() {
        let mut model = host();
        assert!(crate::tabs::open(&mut model, 0));
        assert!(split_focused(&mut model, 0, Axis::Horizontal));
        let mut rt = rune::Runtime::new(
            model,
            crate::chrome::view,
            (800.0, 500.0),
            rune::Env::new(true, 1.0),
        );
        rt.frame(0.0);
        for tab in ["tab-0", "tab-1", "tab-0"] {
            let (x, y) = rt.find(tab).expect("tab");
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.0);
            let leaving: Vec<_> = rt
                .elements()
                .into_iter()
                .filter(|el| el.exiting)
                .filter_map(|el| el.key)
                .filter(|key| key.starts_with("pane") || key.starts_with("divider"))
                .collect();
            assert!(leaving.is_empty(), "after {tab}, still drawn: {leaving:?}");
        }
    }

    #[test]
    fn a_path_is_one_shell_word() {
        assert_eq!(shell_word(Path::new("src/main.rs")), "src/main.rs");
        let spaced = shell_word(Path::new("/tmp/a b.txt"));
        let quoted = shell_word(Path::new("it's here.txt"));
        if cfg!(windows) {
            assert_eq!(spaced, "\"/tmp/a b.txt\"");
            assert_eq!(quoted, "\"it's here.txt\"");
        } else {
            assert_eq!(spaced, "'/tmp/a b.txt'");
            assert_eq!(quoted, r"'it'\''s here.txt'");
        }
    }

    /// The lone pane is wired with a sentinel mark, which a paste must resolve.
    #[test]
    fn a_drop_on_a_lone_pane_reaches_it() {
        let mut rt = rune::Runtime::new(
            host(),
            crate::chrome::view,
            (800.0, 500.0),
            rune::Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let surface = rt.state.terminal.focus_primary().unwrap().surface.id();
        let (x, y) = rt.find(SINGLE_PANE).expect("the pane");
        let files = vec![PathBuf::from("notes.txt")];
        rt.drag_files(files.clone(), Some((x, y)));
        rt.drop_files(files, Some((x, y)));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.shared.take_output(), b"notes.txt");
        assert_eq!(rt.state.shared.take_output_surface(), Some(surface));
    }

    /// The files go into the pane they were dropped on, not the focused one.
    #[test]
    fn a_drop_pastes_the_paths_into_the_pane_under_it() {
        let mut model = host();
        assert!(split_focused(&mut model, 0, Axis::Horizontal));
        let focused = model.window(0).unwrap().tabs[0].focused;
        let other = leaves(&model.window(0).unwrap().tabs[0].root)
            .into_iter()
            .find(|leaf| leaf.id != focused)
            .expect("the other pane");
        let (mark, surface) = (other.mark, other.surface);
        let mut rt = rune::Runtime::new(
            model,
            crate::chrome::view,
            (800.0, 500.0),
            rune::Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let (x, y) = rt.find(&format!("pane-{mark}")).expect("the other pane");
        let files = vec![PathBuf::from("notes.txt"), PathBuf::from("a b.txt")];
        rt.drag_files(files.clone(), Some((x, y)));
        rt.drop_files(files, Some((x, y)));
        rt.frame(1.0 / 60.0);
        let pasted = if cfg!(windows) {
            "notes.txt \"a b.txt\""
        } else {
            "notes.txt 'a b.txt'"
        };
        assert_eq!(rt.state.shared.take_output(), pasted.as_bytes());
        assert_eq!(rt.state.shared.take_output_surface(), Some(surface));
    }
}
