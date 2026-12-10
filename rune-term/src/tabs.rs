//! Tabs in one window. Each tab is one shell. The strip selects one,
//! and that shell is the pane keys and the grid follow.

use std::ops::Range;

use rune::Tx;
use term_vt::SurfaceId;

use crate::chrome::{Leaf, LeafId, Node, Tab, TabGroupId, TabStatus};
use crate::closing::{self, Close};
use crate::delegate;
use crate::model::Model;

/// A new shell, selected. The leaf fills the window.
pub fn open(model: &mut Model) -> bool {
    let profile = model.config.default_profile_name().to_owned();
    open_with_profile(model, &profile)
}

/// A new shell using `profile`, selected. The leaf fills the window.
/// Unknown profiles, or profiles whose backend is unavailable, fall back
/// to the default profile.
pub fn open_with_profile(model: &mut Model, profile: &str) -> bool {
    let mut profile = if model.config.profile(profile).is_some() {
        profile.to_owned()
    } else {
        model.config.default_profile_name().to_owned()
    };
    if let Err(err) = model.config.validate_backend(&profile) {
        eprintln!("rune-term: profile '{profile}': {err}; using default profile");
        profile = model.config.default_profile_name().to_owned();
    }
    apply_profile_for_new_tab(model, &profile);
    if crate::mux::open_profile(model, &profile) {
        return true;
    }
    let inherited = inherited_cwd(model);
    open_local(model, &profile, None, &[], inherited.as_deref());
    true
}

/// A new tab whose pane runs `program` with `args`, with the profile's
/// settings, selected: a vibe session tab does this. Local backends only.
pub fn open_program(
    model: &mut Model,
    profile: &str,
    program: &str,
    args: &[String],
    cwd: Option<&str>,
) -> SurfaceId {
    let profile = if model.config.profile(profile).is_some() {
        profile.to_owned()
    } else {
        model.config.default_profile_name().to_owned()
    };
    apply_profile_for_new_tab(model, &profile);
    let cwd = match cwd {
        Some(cwd) => Some(cwd.to_owned()),
        None => inherited_cwd(model),
    };
    open_local(model, &profile, Some(program), args, cwd.as_deref())
}

fn open_local(
    model: &mut Model,
    profile: &str,
    program: Option<&str>,
    args: &[String],
    inherited: Option<&str>,
) -> SurfaceId {
    let (leaf_n, mark) = next_ids(model);
    let id = LeafId(leaf_n);
    let group = local_group(model, profile);
    let tab_profile = profile.to_owned();
    model.tabs.push(Tab {
        title: "rune-term".to_string(),
        profile: tab_profile,
        root: Node::Leaf(Leaf {
            id,
            surface: 0,
            mark,
            cols: 80,
            rows: 24,
        }),
        focused: id,
        group,
        window: None,
        fit: None,
        status: None,
        mru: None,
    });
    model.active = model.tabs.len() - 1;
    let surface = match program {
        None => delegate::open_host(model, mark, 0, 0, Some(profile), inherited),
        Some(program) => {
            delegate::open_program(model, mark, 0, 0, profile, program, args, inherited)
        }
    };
    if let Some(leaf) = find_leaf_mut(&mut model.tabs[model.active].root, id) {
        leaf.surface = surface;
    }
    model.terminal.show(surface);
    surface
}

/// A tab whose pane is a shell a keeper holds: no shell is spawned.
#[cfg(all(unix, feature = "pty"))]
pub(crate) fn open_adopted(model: &mut Model, ad: crate::handover::Adopted) -> bool {
    let profile = ad
        .profile
        .clone()
        .unwrap_or_else(|| model.config.default_profile_name().to_string());
    let kept_title = ad.title.clone();
    let kept_status = ad.status.clone();
    let (leaf_n, mark) = next_ids(model);
    let id = LeafId(leaf_n);
    let surface = delegate::open_adopted(model, mark, ad);
    let (cols, rows) = model
        .terminal
        .get(surface)
        .map(|host| (host.cols, host.rows))
        .unwrap_or((80, 24));
    let group = local_group(model, &profile);
    let title = if kept_title.is_empty() {
        "rune-term".to_owned()
    } else {
        kept_title
    };
    let status = kept_status.filter(|status| *status != TabStatus::default());
    model.tabs.push(Tab {
        title,
        profile,
        root: Node::Leaf(Leaf {
            id,
            surface,
            mark,
            cols,
            rows,
        }),
        focused: id,
        group,
        window: None,
        fit: None,
        status,
        mru: Some(surface),
    });
    model.active = model.tabs.len() - 1;
    model.terminal.show(surface);
    true
}

/// The group a local tab joins when its profile declares one: the group
/// labeled with that name, never one a mux owns. `None` when the profile
/// sets no group.
fn local_group(model: &mut Model, profile: &str) -> Option<TabGroupId> {
    let name = model.config.profile(profile)?.group.clone()?;
    if let Some(id) = model
        .tab_groups
        .iter()
        .find(|group| {
            group.label == name && model.muxes.iter().all(|mux| mux.group != group.id)
        })
        .map(|group| group.id)
    {
        return Some(id);
    }
    let id = crate::mux::next_group_id();
    model.tab_groups.push(crate::chrome::TabGroup {
        id,
        label: name,
        collapsed: false,
        lost: false,
    });
    Some(id)
}

fn apply_profile_for_new_tab(model: &mut Model, profile: &str) {
    let resolved = model.config.resolve_profile(profile);
    crate::metrics::apply_font(model, &resolved);
    if resolved.theme != model.palette.name {
        model.palette = model.config.resolve_palette_for(profile);
        model.terminal.invalidate_theme();
    }
}

/// Select `index`. False when it is missing or already selected.
pub fn select(model: &mut Model, index: usize) -> bool {
    if index >= model.tabs.len() || index == model.active {
        return false;
    }
    model.active = index;
    apply_active_profile(model);
    show_active(model);
    clear_bell(model, index);
    true
}

/// A tab's bell is answered by looking at it: clear the dot when selected.
pub fn clear_bell(model: &mut Model, index: usize) {
    let Some(tab) = model.tabs.get(index) else {
        return;
    };
    for surface in surfaces_of(&tab.root) {
        if let Some(host) = model.terminal.get_mut(surface) {
            host.bell = false;
        }
    }
}

/// `1` is the first tab.
pub fn select_digit(model: &mut Model, digit: u8) -> bool {
    let Some(index) = usize::from(digit).checked_sub(1) else {
        return false;
    };
    select(model, index)
}

/// Move by `delta` tabs, wrapping. False when the selection does not move.
pub fn cycle(model: &mut Model, delta: i32) -> bool {
    let n = model.tabs.len();
    if n == 0 {
        return false;
    }
    let next = (model.active as i32 + delta).rem_euclid(n as i32) as usize;
    select(model, next)
}

/// A session's pane splits in the session; any other in this tab.
pub fn split(model: &mut Model, axis: crate::split::Axis, tx: &mut Tx) {
    if crate::mux::split(model, axis) {
        return;
    }
    if crate::chrome_view::split_focused(model, axis) {
        show_active(model);
        focus_active(model, tx);
    }
}

/// Whether the selected tab holds more than one pane of its own; a session's
/// panes are the session's.
pub fn has_panes(model: &Model) -> bool {
    model
        .tabs
        .get(model.active)
        .is_some_and(|tab| tab.group.is_none() && matches!(tab.root, Node::Split { .. }))
}

/// Close the focused pane, or the tab when it has no other.
pub fn close_pane(model: &mut Model, tx: &mut Tx) {
    let index = model.active;
    let close = if crate::mux::kills(model, index) {
        crate::mux::pane_close(model)
    } else if has_panes(model) {
        focused_surface(&model.tabs[index]).map(Close::Pane)
    } else {
        None
    };
    if let Some(close) = close.or_else(|| closing::tab(model, index)) {
        closing::request(model, close, tx);
    }
}

/// The tab's close button: a session's window is killed unless its profile
/// keeps it, hidden; any other tab closes.
pub fn close_tab(model: &mut Model, index: usize, tx: &mut Tx) {
    let close = crate::mux::kills(model, index)
        .then(|| crate::mux::window_close(model, index))
        .flatten();
    if let Some(close) = close.or_else(|| closing::tab(model, index)) {
        closing::request(model, close, tx);
    }
}

/// The tab menu's Close Window: a session's window ends, whatever its profile says.
pub fn kill_window(model: &mut Model, index: usize, tx: &mut Tx) {
    if let Some(close) = crate::mux::window_close(model, index) {
        closing::request(model, close, tx);
    }
}

/// Close `index`. The last one closes the window.
pub fn close(model: &mut Model, index: usize, tx: &mut Tx) {
    let Some(tab) = model.tabs.get(index) else {
        return;
    };
    let group = tab.group;
    crate::mux::hide(model, index);
    let ids = surfaces_of(&model.tabs[index].root);
    for id in ids {
        model.shared.forget(id);
        model.terminal.remove(id);
    }
    model.tabs.remove(index);
    if let Some(gid) = group {
        prune_group(model, gid);
    }
    if model.tabs.is_empty() {
        model.active = 0;
        model.tab_groups.clear();
        tx.close_window();
        return;
    }
    if index < model.active {
        model.active -= 1;
    } else if model.active >= model.tabs.len() {
        model.active = model.tabs.len() - 1;
    }
    show_active(model);
    focus_active(model, tx);
}

/// Remove a group entry when no tabs belong to it. A session's group stays
/// while every window is hidden.
pub fn prune_group(model: &mut Model, group: crate::chrome::TabGroupId) {
    let attached = model.muxes.iter().any(|mux| mux.group == group);
    if !attached && !model.tabs.iter().any(|t| t.group == Some(group)) {
        model.tab_groups.retain(|g| g.id != group);
    }
}

/// A drag along the strip. `group` is the group whose tabs it reorders, or `None` for the
/// strip's blocks; `from` and `to` count within that.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct StripDrag {
    pub group: Option<TabGroupId>,
    pub from: usize,
    pub to: usize,
    pub dx: f32,
}

/// What the strip moves as one: a group with its tabs, or a tab in no group.
pub(crate) fn blocks(tabs: &[Tab]) -> Vec<Range<usize>> {
    let mut blocks: Vec<Range<usize>> = Vec::new();
    for (index, tab) in tabs.iter().enumerate() {
        match blocks.last_mut() {
            Some(last) if tab.group.is_some() && tabs[last.start].group == tab.group => {
                last.end = index + 1;
            }
            _ => blocks.push(index..index + 1),
        }
    }
    blocks
}

/// Where an item dragged `dx` points from slot `from` lands: past a neighbour once it has
/// covered half of it.
pub(crate) fn landing(widths: &[f32], from: usize, dx: f32) -> usize {
    let (mut to, mut travel) = (from, dx);
    while to + 1 < widths.len() && travel > widths[to + 1] / 2.0 {
        travel -= widths[to + 1];
        to += 1;
    }
    while to > 0 && travel < -widths[to - 1] / 2.0 {
        travel += widths[to - 1];
        to -= 1;
    }
    to
}

/// Move block `from` to `to`. The selected tab stays selected.
pub(crate) fn move_block(model: &mut Model, from: usize, to: usize) {
    let mut blocks = blocks(&model.tabs);
    if from >= blocks.len() || to >= blocks.len() {
        return;
    }
    let moved = blocks.remove(from);
    blocks.insert(to, moved);
    reorder(model, blocks.into_iter().flatten().collect());
}

/// Move the tab at `from` among `group`'s tabs to `to`.
pub(crate) fn move_in_group(model: &mut Model, group: TabGroupId, from: usize, to: usize) {
    let Some(range) = blocks(&model.tabs)
        .into_iter()
        .find(|range| model.tabs[range.start].group == Some(group))
    else {
        return;
    };
    let mut inside: Vec<usize> = range.clone().collect();
    if from >= inside.len() || to >= inside.len() {
        return;
    }
    let moved = inside.remove(from);
    inside.insert(to, moved);
    let order = (0..range.start)
        .chain(inside)
        .chain(range.end..model.tabs.len())
        .collect();
    reorder(model, order);
}

/// `order` lists the old index of each tab in its new place.
fn reorder(model: &mut Model, order: Vec<usize>) {
    let mut old: Vec<Option<Tab>> = std::mem::take(&mut model.tabs)
        .into_iter()
        .map(Some)
        .collect();
    model.tabs = order
        .iter()
        .map(|index| old[*index].take().expect("each tab once"))
        .collect();
    model.active = order
        .iter()
        .position(|index| *index == model.active)
        .unwrap_or(0);
}

/// Bring the selected tab back into the strip and focus its pane. Opening one
/// past the window's edge would leave its box off to the side.
pub fn reveal(model: &Model, tx: &mut Tx) {
    if model.tabs.is_empty() {
        return;
    }
    tx.scroll_into_view_in("tabs", format!("tab-{}", model.active));
    focus_active(model, tx);
}

/// Point the pane at the selected tab. A shell exit calls this too.
pub fn show_active(model: &mut Model) {
    apply_active_profile(model);
    let Some(id) = model.tabs.get(model.active).and_then(surface_of) else {
        return;
    };
    model.terminal.show(id);
}

pub(crate) fn apply_active_profile(model: &mut Model) {
    let Some(profile) = model.tabs.get(model.active).map(|t| t.profile.clone()) else {
        return;
    };
    let resolved = model.config.resolve_profile(&profile);
    crate::metrics::apply_font(model, &resolved);
    if resolved.theme != model.palette.name {
        model.palette = model.config.resolve_palette_for(&profile);
        model.terminal.invalidate_theme();
    }
}

/// Focus the active tab's focused pane element, so keyboard input lands there.
pub fn focus_active(model: &Model, tx: &mut Tx) {
    let Some(tab) = model.tabs.get(model.active) else {
        return;
    };
    if let Node::Leaf(_) = tab.root {
        tx.focus(crate::chrome_view::SINGLE_PANE, false);
        return;
    }
    let Some(mark) = mark_at(&tab.root, tab.focused).or_else(|| first_mark(&tab.root)) else {
        return;
    };
    tx.focus(format!("pane-{mark}"), false);
}

/// The shell this tab shows.
pub fn surface_of(tab: &Tab) -> Option<SurfaceId> {
    focused_surface(tab).filter(|id| *id != 0)
}

/// The directory this tab's shell is in. OSC 7 or the foreground process on
/// its focused pane, falling back to the profile's configured directory.
pub(crate) fn cwd(model: &Model, tab: &Tab) -> Option<String> {
    let surface = surface_of(tab)
        .or(tab.mru)
        .or_else(|| surfaces_of(&tab.root).first().copied())?;
    if let Some(cwd) = model
        .terminal
        .get(surface)
        .and_then(|host| host.surface.working_dir())
        .filter(|cwd| !cwd.trim().is_empty())
    {
        return Some(cwd);
    }
    // A local pane's pty gives the foreground process's cwd directly, no
    // OSC 7 needed. A mux pane has no local pty, so there only OSC 7 counts.
    #[cfg(feature = "pty")]
    if tab.group.is_none() {
        if let Some(cwd) = model.shared.cwd_of(surface) {
            return Some(cwd);
        }
    }
    model
        .config
        .profile(&tab.profile)
        .and_then(|profile| profile.cwd.clone())
        .filter(|cwd| !cwd.trim().is_empty())
}

/// Flag a chrome redraw when any tab's caption cwd changed (a `cd` in a
/// pane). The strip re-renders only when told, so without this the caption
/// goes stale until something else touches the strip.
pub fn sync_cwd_chrome(model: &mut Model) -> bool {
    let mut changed = false;
    for tab in &model.tabs {
        let Some(surface) = surface_of(tab).or(tab.mru) else {
            continue;
        };
        let Some(cwd) = cwd(model, tab) else {
            continue;
        };
        if model.cwd_seen.get(&surface).map(String::as_str) != Some(&cwd) {
            model.cwd_seen.insert(surface, cwd);
            changed = true;
        }
    }
    changed
}

/// Where a new local surface starts: the active tab's directory, when the
/// setting says so. A tmux group's panes take their directory from tmux.
pub(crate) fn inherited_cwd(model: &Model) -> Option<String> {
    if !model.config.settings.inherit_cwd {
        return None;
    }
    let tab = model.tabs.get(model.active)?;
    if tab.group.is_some() {
        return None;
    }
    cwd(model, tab)
}

/// The tab holding a surface, for events that name a shell rather than a tab.
pub fn tab_of_surface(model: &Model, surface: SurfaceId) -> Option<usize> {
    model
        .tabs
        .iter()
        .position(|tab| contains(&tab.root, surface))
}

/// Select the tab and pane that owns `surface`, for a notification click.
pub fn focus_surface(model: &mut Model, surface: SurfaceId, tx: &mut rune::Tx) -> bool {
    let Some(index) = tab_of_surface(model, surface) else {
        return false;
    };
    let mut leaf = None;
    walk(&model.tabs[index].root, &mut |one| {
        if one.surface == surface {
            leaf = Some(one.id);
        }
    });
    let Some(id) = leaf else {
        return false;
    };
    if index != model.active {
        select(model, index);
    }
    model.tabs[model.active].focused = id;
    show_active(model);
    reveal(model, tx);
    true
}

/// The status a pane shows: its root record, or the latest nested one while
/// no root exists.
pub fn shown_status(model: &Model, surface: SurfaceId) -> Option<TabStatus> {
    model
        .pane_status
        .get(&surface)
        .or_else(|| model.pane_nested.get(&surface).map(|(_, status)| status))
        .cloned()
}

/// Drop every 7501 record of `surface` and the OSC title its program set,
/// then show what is left. A prompt, a RIS and a 7577 clear all land here:
/// each means the program that reported is gone, so the root goes with its
/// nested records and the title falls back to the shell's.
pub fn reset_program_text(model: &mut Model, surface: SurfaceId) -> bool {
    let records =
        model.pane_status.remove(&surface).is_some() | model.pane_nested.remove(&surface).is_some();
    let title = match model.terminal.get_mut(surface) {
        Some(host) if !host.title.is_empty() => {
            host.title.clear();
            true
        }
        _ => false,
    };
    let followed = follow_pane(model, surface);
    records || title || followed
}

/// Show `surface` and make the tab's title and status those of that pane.
/// Every pane switch goes through here: assigning them one at a time left the
/// tab on the old pane's title whenever the new one had none.
pub fn follow_pane(model: &mut Model, surface: SurfaceId) -> bool {
    let Some(index) = tab_of_surface(model, surface) else {
        return false;
    };
    let mut changed = model.tabs[index].mru != Some(surface);
    model.tabs[index].mru = Some(surface);
    let title = model
        .terminal
        .get(surface)
        .map(|host| host.title.clone())
        .filter(|title| !title.is_empty())
        .unwrap_or_default();
    let status = shown_status(model, surface);
    let tab = &mut model.tabs[index];
    if tab.title != title {
        tab.title = title;
        changed = true;
    }
    if tab.status != status {
        tab.status = status;
        changed = true;
    }
    changed
}

/// Set or clear the status shown by the tab that owns `surface`.
pub fn set_status(model: &mut Model, surface: SurfaceId, status: Option<TabStatus>) -> bool {
    let Some(index) = tab_of_surface(model, surface) else {
        return false;
    };
    if model.tabs[index].status == status {
        return false;
    }
    model.tabs[index].status = status;
    true
}

/// Note that `surface` is the pane whose title and status the strip should show.
pub fn note_mru(model: &mut Model, surface: SurfaceId) -> bool {
    let Some(index) = tab_of_surface(model, surface) else {
        return false;
    };
    if model.tabs[index].mru == Some(surface) {
        return false;
    }
    model.tabs[index].mru = Some(surface);
    true
}

/// Restore the strip text from the pane the tab now follows.
pub fn restore_mru(model: &mut Model, index: usize) -> bool {
    let mru = model.tabs[index].mru;
    let Some(surface) = mru else {
        return false;
    };
    let title = model
        .terminal
        .get(surface)
        .map(|host| host.title.clone())
        .filter(|title| !title.is_empty());
    let status = shown_status(model, surface);
    let mut changed = false;
    if let Some(title) = title {
        if model.tabs[index].title != title {
            model.tabs[index].title = title;
            changed = true;
        }
    }
    if model.tabs[index].status != status {
        model.tabs[index].status = status;
        changed = true;
    }
    changed
}

/// OSC title lands on the tab that owns the shell.
pub fn set_title(model: &mut Model, surface: SurfaceId, title: String) {
    for tab in &mut model.tabs {
        if contains(&tab.root, surface) {
            tab.title = title;
            return;
        }
    }
}

pub(crate) fn next_ids(model: &Model) -> (u32, u32) {
    let mut leaf = 0;
    let mut mark = 0;
    for tab in &model.tabs {
        walk(&tab.root, &mut |one| {
            leaf = leaf.max(one.id.0);
            mark = mark.max(one.mark);
        });
    }
    (leaf.saturating_add(1), mark.saturating_add(1))
}

fn focused_surface(tab: &Tab) -> Option<SurfaceId> {
    surface_at(&tab.root, tab.focused).or_else(|| first_surface(&tab.root))
}

fn surface_at(node: &Node, id: LeafId) -> Option<SurfaceId> {
    match node {
        Node::Leaf(leaf) if leaf.id == id => Some(leaf.surface),
        Node::Leaf(_) => None,
        Node::Split { left, right, .. } => surface_at(left, id).or_else(|| surface_at(right, id)),
    }
}

fn first_surface(node: &Node) -> Option<SurfaceId> {
    match node {
        Node::Leaf(leaf) => Some(leaf.surface),
        Node::Split { left, .. } => first_surface(left),
    }
}

fn mark_at(node: &Node, id: LeafId) -> Option<u32> {
    match node {
        Node::Leaf(leaf) if leaf.id == id => Some(leaf.mark),
        Node::Leaf(_) => None,
        Node::Split { left, right, .. } => mark_at(left, id).or_else(|| mark_at(right, id)),
    }
}

fn first_mark(node: &Node) -> Option<u32> {
    match node {
        Node::Leaf(leaf) => Some(leaf.mark),
        Node::Split { left, .. } => first_mark(left),
    }
}

fn contains(node: &Node, surface: SurfaceId) -> bool {
    match node {
        Node::Leaf(leaf) => leaf.surface == surface,
        Node::Split { left, right, .. } => contains(left, surface) || contains(right, surface),
    }
}

pub(crate) fn surfaces_of(node: &Node) -> Vec<SurfaceId> {
    let mut ids = Vec::new();
    walk(node, &mut |leaf| {
        if leaf.surface != 0 {
            ids.push(leaf.surface);
        }
    });
    ids
}

pub(crate) fn walk(node: &Node, f: &mut dyn FnMut(&Leaf)) {
    match node {
        Node::Leaf(leaf) => f(leaf),
        Node::Split { left, right, .. } => {
            walk(left, f);
            walk(right, f);
        }
    }
}

fn find_leaf_mut(node: &mut Node, id: LeafId) -> Option<&mut Leaf> {
    match node {
        Node::Leaf(leaf) if leaf.id == id => Some(leaf),
        Node::Leaf(_) => None,
        Node::Split { left, right, .. } => {
            find_leaf_mut(left, id).or_else(|| find_leaf_mut(right, id))
        }
    }
}

#[cfg(all(test, not(feature = "pty")))]
mod tests {
    use super::*;
    use crate::delegate;
    use crate::model;

    fn host() -> Model {
        let mut model = model::init();
        delegate::setup(&mut model, std::sync::Arc::new(|| {}));
        model
    }

    fn shown(model: &Model) -> SurfaceId {
        model.terminal.shown_id().expect("shown surface")
    }

    /// A cd in a pane changes the caption cwd and flags a strip redraw;
    /// without the flag the strip would show the stale path until something
    /// else repaints it.
    /// The bell dot is answered by looking at the tab: selecting it clears.
    #[test]
    fn selecting_a_tab_clears_its_bell_dot() {
        let mut model = host();
        open(&mut model);
        let s0 = surface_of(&model.tabs[0]).unwrap();
        model.terminal.get_mut(s0).unwrap().bell = true;
        // open() left the new tab active; selecting tab 0 answers the bell.
        assert!(select(&mut model, 0));
        assert!(!model.terminal.get(s0).unwrap().bell, "the dot stayed");
    }

    #[test]
    fn a_cwd_change_flags_a_chrome_redraw() {
        let mut model = host();
        open(&mut model);
        let surface = surface_of(&model.tabs[model.active]).unwrap();
        assert!(sync_cwd_chrome(&mut model) == false || model.cwd_seen.is_empty());
        model
            .terminal
            .get(surface)
            .unwrap()
            .surface
            .inject_output(b"\x1b]7;file://localhost/usr\x07");
        assert!(sync_cwd_chrome(&mut model), "first cwd flags a redraw");
        assert!(!sync_cwd_chrome(&mut model), "unchanged cwd does not");
        model
            .terminal
            .get(surface)
            .unwrap()
            .surface
            .inject_output(b"\x1b]7;file://localhost/var\x07");
        assert!(sync_cwd_chrome(&mut model), "a cd flags a redraw");
        assert_eq!(model.cwd_seen.get(&surface).map(String::as_str), Some("/var"));
    }

    #[test]
    fn a_profile_group_joins_its_tabs_and_only_theirs() {
        let mut model = host();
        let profile = model.config.default_profile_name().to_owned();
        model.config.profile_mut(&profile).unwrap().group = Some("work".to_owned());
        open(&mut model);
        open(&mut model);
        let first = model.tabs[model.tabs.len() - 2].group;
        let second = model.tabs[model.tabs.len() - 1].group;
        assert_eq!(first, second, "both tabs join the group");
        assert!(first.is_some());
        let id = first.unwrap();
        assert_eq!(
            model.tab_groups.iter().find(|g| g.id == id).map(|g| g.label.as_str()),
            Some("work")
        );
        // A profile without a group stays ungrouped.
        let mut model = host();
        open(&mut model);
        assert_eq!(model.tabs.last().unwrap().group, None);
    }

    fn active_surface(model: &Model) -> SurfaceId {
        surface_of(&model.tabs[model.active]).expect("active tab surface")
    }

    #[test]
    fn cwd_falls_back_to_the_profile_directory() {
        let mut model = host();
        let profile = model.config.default_profile_name().to_owned();
        model.config.profile_mut(&profile).unwrap().cwd = Some("/srv/app".into());
        let tab = Tab {
            title: String::new(),
            profile,
            root: Node::Leaf(Leaf {
                id: LeafId(1),
                surface: 9999,
                mark: 0,
                cols: 80,
                rows: 24,
            }),
            focused: LeafId(1),
            group: None,
            window: None,
            fit: None,
            status: None,
            mru: None,
        };
        assert_eq!(cwd(&model, &tab).as_deref(), Some("/srv/app"));
    }

    #[test]
    fn a_new_shell_starts_where_the_active_shell_is() {
        let mut model = host();
        model
            .terminal
            .primary_mut()
            .unwrap()
            .surface
            .inject_output(b"\x1b]7;file:///tmp/inherited\x07");
        assert_eq!(inherited_cwd(&model).as_deref(), Some("/tmp/inherited"));

        model.config.settings.inherit_cwd = false;
        assert_eq!(inherited_cwd(&model), None, "the setting turns it off");
        model.config.settings.inherit_cwd = true;

        model.tabs[model.active].group = Some(TabGroupId(3));
        assert_eq!(
            inherited_cwd(&model),
            None,
            "tmux owns its panes' directory"
        );
    }

    #[test]
    fn open_adds_and_selects_a_new_tab_with_its_surface() {
        let mut model = host();
        assert_eq!(model.tabs.len(), 1);
        let first = shown(&model);
        assert!(open(&mut model));
        assert_eq!(model.tabs.len(), 2);
        assert_eq!(model.active, 1);
        let second = shown(&model);
        assert_ne!(second, first);
        assert_eq!(active_surface(&model), second);
        assert_eq!(model.terminal.len(), 2);
    }

    #[test]
    fn select_switches_active_tab_and_shown_surface() {
        let mut model = host();
        open(&mut model);
        open(&mut model);
        let s0 = surface_of(&model.tabs[0]).unwrap();
        let s1 = surface_of(&model.tabs[1]).unwrap();
        let s2 = surface_of(&model.tabs[2]).unwrap();
        assert_eq!(shown(&model), s2);
        assert!(!select(&mut model, 2));
        assert!(select(&mut model, 0));
        assert_eq!(model.active, 0);
        assert_eq!(shown(&model), s0);
        assert!(select(&mut model, 1));
        assert_eq!(shown(&model), s1);
        assert!(!select(&mut model, 99));
    }

    #[test]
    fn select_digit_is_one_based_and_cycle_wraps() {
        let mut model = host();
        open(&mut model);
        open(&mut model);
        assert!(!select_digit(&mut model, 0));
        assert!(select_digit(&mut model, 1));
        assert_eq!(model.active, 0);
        assert!(select_digit(&mut model, 3));
        assert_eq!(model.active, 2);
        assert!(cycle(&mut model, 1));
        assert_eq!(model.active, 0);
        assert!(cycle(&mut model, -1));
        assert_eq!(model.active, 2);
        assert_eq!(shown(&model), surface_of(&model.tabs[2]).unwrap());
    }

    #[test]
    fn closing_a_tab_before_active_keeps_selection_and_surface() {
        let mut model = host();
        open(&mut model);
        open(&mut model);
        let s1 = surface_of(&model.tabs[1]).unwrap();
        let s2 = surface_of(&model.tabs[2]).unwrap();
        assert_eq!(model.active, 2);
        close(&mut model, 0, &mut Tx::default());
        assert_eq!(model.tabs.len(), 2);
        assert_eq!(model.active, 1);
        assert_eq!(surface_of(&model.tabs[0]).unwrap(), s1);
        assert_eq!(shown(&model), s2);
    }

    #[test]
    fn closing_active_tab_selects_a_valid_tab_and_shows_it() {
        let mut model = host();
        open(&mut model);
        open(&mut model);
        let s0 = surface_of(&model.tabs[0]).unwrap();
        let s2 = surface_of(&model.tabs[2]).unwrap();
        assert!(select(&mut model, 1));
        close(&mut model, 1, &mut Tx::default());
        assert_eq!(model.tabs.len(), 2);
        assert!(model.active < model.tabs.len());
        assert_eq!(shown(&model), active_surface(&model));
        assert!(shown(&model) == s0 || shown(&model) == s2);
        let active = model.active;
        close(&mut model, active, &mut Tx::default());
        assert_eq!(model.tabs.len(), 1);
        assert_eq!(model.active, 0);
    }

    #[test]
    fn open_with_profile_records_profile_and_falls_back_for_unknown() {
        let mut model = host();
        model.config.ensure_profile("Work").font_size = Some(16.0);
        assert!(open_with_profile(&mut model, "Work"));
        assert_eq!(model.tabs[model.active].profile, "Work");

        assert!(open_with_profile(&mut model, "Missing"));
        assert_eq!(
            model.tabs[model.active].profile,
            model.config.default_profile_name()
        );
    }

    #[test]
    fn each_tab_draws_in_its_own_profiles_font_and_theme() {
        let mut model = host();
        let work = model.config.ensure_profile("Work");
        work.font_size = Some(20.0);
        work.theme = Some("Dracula".to_owned());
        let first = (
            model.font_size,
            model.cell_points,
            model.palette.name.clone(),
        );
        assert!(open_with_profile(&mut model, "Work"));
        let second = (
            model.font_size,
            model.cell_points,
            model.palette.name.clone(),
        );
        assert_eq!(second.0, 20.0);
        assert_eq!(second.2, "Dracula");
        assert!(select(&mut model, 0));
        assert_eq!(
            (
                model.font_size,
                model.cell_points,
                model.palette.name.clone()
            ),
            first
        );
        assert!(select(&mut model, 1));
        assert_eq!(
            (
                model.font_size,
                model.cell_points,
                model.palette.name.clone()
            ),
            second
        );
    }

    #[test]
    fn open_with_unavailable_backend_falls_back_to_default() {
        let mut model = host();
        model.config.ensure_profile("Remote").backend = "ssh".to_owned();
        assert!(open_with_profile(&mut model, "Remote"));
        assert_eq!(
            model.tabs[model.active].profile,
            model.config.default_profile_name()
        );
    }

    #[test]
    fn show_active_resyncs_shown_surface_to_focused_tab() {
        let mut model = host();
        open(&mut model);
        let s0 = surface_of(&model.tabs[0]).unwrap();
        model.active = 0;
        model.terminal.show(surface_of(&model.tabs[1]).unwrap());
        assert_ne!(shown(&model), s0);
        show_active(&mut model);
        assert_eq!(shown(&model), s0);
    }

    #[test]
    fn a_tab_starts_without_a_status() {
        let model = model::init();
        assert_eq!(model.tabs[0].status, None);
    }

    #[test]
    fn set_title_updates_the_owning_tab() {
        let mut model = host();
        open(&mut model);
        let s1 = surface_of(&model.tabs[1]).unwrap();
        set_title(&mut model, s1, "other".to_string());
        assert_eq!(model.tabs[0].title, "rune-term");
        assert_eq!(model.tabs[1].title, "other");
    }
}
