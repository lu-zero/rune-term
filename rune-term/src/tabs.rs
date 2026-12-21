//! Tabs in one window. Each tab is one shell. The strip selects one,
//! and that shell is the pane keys and the grid follow.

use std::ops::Range;

use rune::Tx;
use term_vt::SurfaceId;

use crate::chrome::{Leaf, LeafId, Node, Tab, TabGroupId, TabStatus};
use crate::closing::{self, Close};
use crate::delegate;
use crate::model::Model;

/// A new shell in window `window`, selected. The leaf fills it.
pub fn open(model: &mut Model, window: crate::model::WindowId) -> bool {
    let profile = model.config.default_profile_name().to_owned();
    open_with_profile(model, window, &profile)
}

/// A new shell using `profile`, selected. The leaf fills the window.
/// Unknown profiles, or profiles whose backend is unavailable, fall back
/// to the default profile.
pub fn open_with_profile(model: &mut Model, window: crate::model::WindowId, profile: &str) -> bool {
    let mut profile = if model.config.profile(profile).is_some() {
        profile.to_owned()
    } else {
        model.config.default_profile_name().to_owned()
    };
    if let Err(err) = model.config.validate_backend(&profile) {
        eprintln!("rune-term: profile '{profile}': {err}; using default profile");
        profile = model.config.default_profile_name().to_owned();
    }
    apply_profile_for_new_tab(model, window, &profile);
    if crate::mux::open_profile(model, window, &profile) {
            return true;
    }
    let inherited = inherited_cwd(model, window);
    open_local(model, window, &profile, None, &[], inherited.as_deref());
    true
}

/// A new tab whose pane runs `program` with `args`, with the profile's
/// settings, selected: a vibe session tab does this. Local backends only.
pub fn open_program(
    model: &mut Model,
    window: crate::model::WindowId,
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
    apply_profile_for_new_tab(model, window, &profile);
    let cwd = match cwd {
        Some(cwd) => Some(cwd.to_owned()),
        None => inherited_cwd(model, window),
    };
    open_local(model, window, &profile, Some(program), args, cwd.as_deref())
}

/// Where a new tab goes in the strip: beside the selected tab, not at the
/// end of a long strip; after that tab's whole group run when it is
/// grouped, so the group stays one block the drag reorder can find.
pub(crate) fn strip_insert_at(model: &Model, window: crate::model::WindowId) -> usize {
    let active = model.active(window);
    model.window(window).map_or(0, |w| {
        if w.tabs.is_empty() {
            return 0;
        }
        let mut at = active + 1;
        if let Some(group) = w.tabs.get(active).and_then(|tab| tab.group) {
            while at < w.tabs.len() && w.tabs[at].group == Some(group) {
                at += 1;
            }
        }
        at
    })
}

fn open_local(
    model: &mut Model,
    window: crate::model::WindowId,
    profile: &str,
    program: Option<&str>,
    args: &[String],
    inherited: Option<&str>,
) -> SurfaceId {
    let (leaf_n, mark) = next_ids(model);
    let id = LeafId(leaf_n);
    let group = local_group(model, window, profile);
    let tab_profile = profile.to_owned();
    // Read before the insert, which shifts the active index.
    let at = strip_insert_at(model, window);
    model.window_mut(window).expect("a window").tabs.insert(
        at,
        Tab {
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
            window_name: None,
            fit: None,
            status: None,
            mru: None,
        },
    );
    let at = at.min(
        model
            .window(window)
            .map_or(0, |w| w.tabs.len())
            .saturating_sub(1),
    );
    model.set_active(window, at);
    let surface = match program {
        None => delegate::open_host(model, mark, 0, 0, Some(profile), inherited),
        Some(program) => {
            delegate::open_program(model, mark, 0, 0, profile, program, args, inherited)
        }
    };
    let active = model.active(window);
    if let Some(leaf) = model
        .window_mut(window)
        .and_then(|w| w.tabs.get_mut(active))
        .and_then(|tab| find_leaf_mut(&mut tab.root, id))
    {
        leaf.surface = surface;
    }
    model.terminal.show_focus(surface);
    surface
}

/// A tab whose pane is a shell a keeper holds: no shell is spawned.
/// Returns the strip index the tab took.
#[cfg(all(unix, feature = "pty"))]
pub(crate) fn open_adopted(
    model: &mut Model,
    window: crate::model::WindowId,
    ad: crate::handover::Adopted,
) -> Option<usize> {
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
    let group = local_group(model, window, &profile);
    let title = if kept_title.is_empty() {
        "rune-term".to_owned()
    } else {
        kept_title
    };
    let status = kept_status.filter(|status| *status != TabStatus::default());
    let at = strip_insert_at(model, window);
    model.window_mut(window).expect("a window").tabs.insert(
        at,
        Tab {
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
            window_name: None,
            fit: None,
            status,
            mru: Some(surface),
        },
    );
    model.set_active(window, at);
    model.terminal.show_focus(surface);
    Some(at)
}

/// The group a local tab joins when its profile declares one: the group
/// labeled with that name, never one a mux owns. `None` when the profile
/// sets no group.
fn local_group(
    model: &mut Model,
    window: crate::model::WindowId,
    profile: &str,
) -> Option<TabGroupId> {
    let name = model.config.profile(profile)?.group.clone()?;
    if let Some(id) = model
        .window(window)
        .and_then(|w| {
            w.tab_groups.iter().find(|group| {
                group.label == name && model.muxes.iter().all(|mux| mux.group != group.id)
            })
        })
        .map(|group| group.id)
    {
        return Some(id);
    }
    let id = crate::mux::next_group_id();
    model
        .window_mut(window)
        .expect("a window")
        .tab_groups
        .push(crate::chrome::TabGroup {
            id,
            label: name,
            collapsed: false,
            lost: false,
        });
    Some(id)
}

fn apply_profile_for_new_tab(model: &mut Model, window: crate::model::WindowId, profile: &str) {
    let resolved = model.config.resolve_profile(profile);
    crate::metrics::apply_font(model, &resolved);
    let _ = window;
    if resolved.theme != model.palette.name {
        model.palette = model.config.resolve_palette_for(profile);
        model.terminal.invalidate_theme();
    }
}

/// Select `index`. False when it is missing or already selected. Moves the
/// selection, profile and shown surface; keyboard focus and strip scroll
/// are the caller's (`focus_active`, `reveal`).
pub fn select(model: &mut Model, window: crate::model::WindowId, index: usize) -> bool {
    let active = model.active(window);
    if index >= model.window(window).map_or(0, |w| w.tabs.len()) || index == active {
        return false;
    }
    model.set_active(window, index);
    apply_active_profile(model, window);
    show_active(model, window);
    clear_bell(model, window, index);
    true
}

/// A press on a strip tab: select it and focus its pane. A press on the
/// active tab keeps the selection and still refocuses, so a click hands
/// the keyboard back to the pane after an overlay. False when no tab sits
/// at `index`.
pub fn click_tab(model: &mut Model, window: crate::model::WindowId, index: usize, tx: &mut Tx) -> bool {
    if !model.window(window).is_some_and(|w| index < w.tabs.len()) {
        return false;
    }
    select(model, window, index);
    focus_active(model, window, tx);
    true
}

/// A tab's bell is answered by looking at it: clear the dot when selected.
pub fn clear_bell(model: &mut Model, window: crate::model::WindowId, index: usize) {
    let Some(tab) = model.tab(window, index) else {
        return;
    };
    for surface in surfaces_of(&tab.root) {
        if let Some(host) = model.terminal.get_mut(surface) {
            host.bell = false;
        }
    }
}

/// `1` is the first tab.
pub fn select_digit(model: &mut Model, window: crate::model::WindowId, digit: u8) -> bool {
    let Some(index) = usize::from(digit).checked_sub(1) else {
        return false;
    };
    select(model, window, index)
}

/// Move by `delta` tabs, wrapping. False when the selection does not move.
pub fn cycle(model: &mut Model, window: crate::model::WindowId, delta: i32) -> bool {
    let n = model.window(window).map_or(0, |w| w.tabs.len());
    if n == 0 {
        return false;
    }
    let next = (model.active(window) as i32 + delta).rem_euclid(n as i32) as usize;
    select(model, window, next)
}

/// A session's pane splits in the session; any other in this tab.
pub fn split(
    model: &mut Model,
    window: crate::model::WindowId,
    axis: crate::split::Axis,
    tx: &mut Tx,
) {
    if crate::mux::split(model, window, axis) {
        return;
    }
    if crate::chrome_view::split_focused(model, window, axis) {
        show_active(model, window);
        focus_active(model, window, tx);
        }
}

/// Whether the selected tab holds more than one pane of its own; a session's
/// panes are the session's.
pub fn has_panes(model: &Model, window: crate::model::WindowId) -> bool {
    model
        .active_tab(window)
        .is_some_and(|tab| tab.group.is_none() && matches!(tab.root, Node::Split { .. }))
}

/// Close the focused pane, or the tab when it has no other.
pub fn close_pane(model: &mut Model, window: crate::model::WindowId, tx: &mut Tx) {
    let index = model.active(window);
    let close = if crate::mux::kills(model, window, index) {
        crate::mux::pane_close(model, window)
    } else if has_panes(model, window) {
        focused_surface(&model.window(window).expect("a window").tabs[index]).map(Close::Pane)
    } else {
        None
    };
    if let Some(close) = close.or_else(|| closing::tab(model, window, index)) {
        closing::request(model, window, close, tx);
    }
}

/// The tab's close button: a session's window is killed unless its profile
/// keeps it, hidden; any other tab closes.
pub fn close_tab(model: &mut Model, window: crate::model::WindowId, index: usize, tx: &mut Tx) {
    let close = crate::mux::kills(model, window, index)
        .then(|| crate::mux::window_close(model, window, index))
        .flatten();
    if let Some(close) = close.or_else(|| closing::tab(model, window, index)) {
        closing::request(model, window, close, tx);
    }
}

/// The tab menu's Close Window: a session's window ends, whatever its profile says.
pub fn kill_window(model: &mut Model, window: crate::model::WindowId, index: usize, tx: &mut Tx) {
    if let Some(close) = crate::mux::window_close(model, window, index) {
        closing::request(model, window, close, tx);
    }
}

/// Close `index`. The last one closes the window.
pub fn close(model: &mut Model, window: crate::model::WindowId, index: usize, tx: &mut Tx) {
    let Some(tab) = model.tab(window, index) else {
        return;
    };
    let group = tab.group;
    crate::mux::hide(model, window, index);
    let ids = surfaces_of(&model.window(window).expect("a window").tabs[index].root);
    for id in ids {
        model.shared.forget(id);
        model.terminal.remove(id);
    }
    model
        .window_mut(window)
        .expect("a window")
        .tabs
        .remove(index);
    if let Some(gid) = group {
        prune_group(model, window, gid);
    }
    if model.window(window).is_none_or(|w| w.tabs.is_empty()) {
        model.set_active(window, 0);
        model
            .window_mut(window)
            .expect("a window")
            .tab_groups
            .clear();
        tx.close_window();
        return;
    }
    let active = model.active(window);
    let count = model.window(window).map_or(0, |w| w.tabs.len());
    model.set_active(window, active_after_removal(active, index, count));
    show_active(model, window);
    focus_active(model, window, tx);
}

/// The selected index after the tab at `index` leaves a strip of `len`
/// tabs (the new length): a removal before the selection shifts it down,
/// and a selection past the new end clamps to the last tab. Both tab
/// removal paths — the close button and a shell exit — go through here.
pub(crate) fn active_after_removal(active: usize, index: usize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    if index < active {
        active - 1
    } else if active >= len {
        len - 1
    } else {
        active
    }
}

/// Remove a group entry when no tabs belong to it. A session's group stays
/// while every window is hidden.
pub fn prune_group(
    model: &mut Model,
    window: crate::model::WindowId,
    group: crate::chrome::TabGroupId,
) {
    let attached = model.muxes.iter().any(|mux| mux.group == group);
    if !attached
        && !model
            .window(window)
            .is_some_and(|w| w.tabs.iter().any(|t| t.group == Some(group)))
    {
        model
            .window_mut(window)
            .expect("a window")
            .tab_groups
            .retain(|g| g.id != group);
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

/// A press on the strip, from down to the click Rune runs after a drop.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum StripGesture {
    #[default]
    Idle,
    Pressed,
    Dragging(StripDrag),
    /// A drop's trailing press is still owed, at the point it released.
    Dropped([f32; 2]),
}

impl StripGesture {
    /// The drag in flight, if any.
    pub(crate) fn drag(&self) -> Option<&StripDrag> {
        match self {
            Self::Dragging(drag) => Some(drag),
            _ => None,
        }
    }

    /// Takes the press Rune runs after a drop. Only a press at the drop's point is
    /// that one; any other clears the drop and runs.
    pub(crate) fn take_drop(&mut self, at: Option<[f32; 2]>) -> bool {
        let Self::Dropped(released) = *self else {
            return false;
        };
        *self = Self::Idle;
        at.is_some_and(|at| (at[0] - released[0]).abs() < 0.5 && (at[1] - released[1]).abs() < 0.5)
    }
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
pub(crate) fn move_block(
    model: &mut Model,
    window: crate::model::WindowId,
    from: usize,
    to: usize,
) {
    let Some(tabs) = model.window(window) else {
        return;
    };
    let mut blocks = blocks(&tabs.tabs);
    if from >= blocks.len() || to >= blocks.len() {
        return;
    }
    let moved = blocks.remove(from);
    blocks.insert(to, moved);
    reorder(model, window, blocks.into_iter().flatten().collect());
}

/// Move the tab at `from` among `group`'s tabs to `to`.
pub(crate) fn move_in_group(
    model: &mut Model,
    window: crate::model::WindowId,
    group: TabGroupId,
    from: usize,
    to: usize,
) {
    let found = {
        let Some(tabs) = model.window(window) else {
            return;
        };
        blocks(&tabs.tabs)
            .into_iter()
            .find(|range| tabs.tabs[range.start].group == Some(group))
    };
    let Some(range) = found else {
        return;
    };
    let mut inside: Vec<usize> = range.clone().collect();
    if from >= inside.len() || to >= inside.len() {
        return;
    }
    let moved = inside.remove(from);
    inside.insert(to, moved);
    let count = model.window(window).map_or(0, |w| w.tabs.len());
    let order = (0..range.start)
        .chain(inside)
        .chain(range.end..count)
        .collect();
    reorder(model, window, order);
}

/// `order` lists the old index of each tab in its new place.
fn reorder(model: &mut Model, window: crate::model::WindowId, order: Vec<usize>) {
    let Some(w) = model.window_mut(window) else {
        return;
    };
    let mut old: Vec<Option<Tab>> = std::mem::take(&mut w.tabs).into_iter().map(Some).collect();
    w.tabs = order
        .iter()
        .map(|index| old[*index].take().expect("each tab once"))
        .collect();
    let active = model.active(window);
    model.set_active(
        window,
        order.iter().position(|index| *index == active).unwrap_or(0),
    );
}

/// Bring the selected tab back into the strip and focus its pane. Opening one
/// past the window's edge would leave its box off to the side.
pub fn reveal(model: &Model, window: crate::model::WindowId, tx: &mut Tx) {
    if model.window(window).is_none_or(|w| w.tabs.is_empty()) {
        return;
    }
    tx.scroll_into_view_in("tabs", format!("tab-{}", model.active(window)));
    focus_active(model, window, tx);
}

/// Point the pane at the selected tab. A shell exit calls this too.
pub fn show_active(model: &mut Model, window: crate::model::WindowId) {
    apply_active_profile(model, window);
    let Some(id) = model.active_tab(window).as_ref().and_then(surface_of) else {
        return;
    };
    model.terminal.show(window as u64, id);
}

pub(crate) fn apply_active_profile(model: &mut Model, window: crate::model::WindowId) {
    let Some(profile) = model.active_tab(window).map(|t| t.profile.clone()) else {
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
pub fn focus_active(model: &Model, window: crate::model::WindowId, tx: &mut Tx) {
    let Some(tab) = model.active_tab(window) else {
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
    let windows = model.window_ids();
    let tabs: Vec<Tab> = windows
        .iter()
        .filter_map(|window| model.window(*window))
        .flat_map(|window| window.tabs.clone())
        .collect();
    for tab in &tabs {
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
pub(crate) fn inherited_cwd(model: &Model, window: crate::model::WindowId) -> Option<String> {
    if !model.config.settings.inherit_cwd {
        return None;
    }
    let tab = model.active_tab(window)?;
    if tab.group.is_some() {
        return None;
    }
    cwd(model, &tab)
}

/// The tab holding a surface, for events that name a shell rather than a tab.
pub fn tab_of_surface(model: &Model, surface: SurfaceId) -> Option<usize> {
    let window = model.window_of_surface(surface)?;
    model
        .window(window)?
        .tabs
        .iter()
        .position(|tab| contains(&tab.root, surface))
}

/// Select the tab and pane that owns `surface`, for a notification click.
pub fn focus_surface(model: &mut Model, surface: SurfaceId, tx: &mut rune::Tx) -> bool {
    let Some(window) = model.window_of_surface(surface) else {
        return false;
    };
    let Some(index) = tab_of_surface(model, surface) else {
        return false;
    };
    let mut leaf = None;
    if let Some(tab) = model.window(window).and_then(|w| w.tabs.get(index)) {
        walk(&tab.root, &mut |one| {
            if one.surface == surface {
                leaf = Some(one.id);
            }
        });
    }
    let Some(id) = leaf else {
        return false;
    };
    if index != model.active(window) {
        select(model, window, index);
    }
    let active = model.active(window);
    if let Some(tab) = model
        .window_mut(window)
        .and_then(|w| w.tabs.get_mut(active))
    {
        tab.focused = id;
    }
    show_active(model, window);
    reveal(model, window, tx);
    true
}

/// The status a pane shows: its root record, or the latest nested one while
/// no root exists.
pub fn shown_status(model: &Model, surface: SurfaceId) -> Option<TabStatus> {
    model
        .pane_program
        .get(&surface)
        .and_then(crate::model::PaneProgram::shown_status)
}

/// Recompute the status the tab that owns `surface` shows from all its panes,
/// and return whether it changed.
pub fn refresh_status(model: &mut Model, surface: SurfaceId) -> bool {
    let Some(window) = model.window_of_surface(surface) else {
        return false;
    };
    let Some(index) = tab_of_surface(model, surface) else {
        return false;
    };
    refresh_tab_status(model, window, index)
}

/// The most pressing status among a tab's panes, so a pane that clears its
/// record does not hide what another pane is doing.
fn refresh_tab_status(model: &mut Model, window: crate::model::WindowId, index: usize) -> bool {
    let Some(tab) = model.window(window).map(|w| &w.tabs[index]) else {
        return false;
    };
    let mru = tab.mru;
    let status = surfaces_of(&tab.root)
        .into_iter()
        .filter_map(|surface| shown_status(model, surface).map(|status| (surface, status)))
        .max_by_key(|(surface, status)| (status.rank(), mru == Some(*surface)))
        .map(|(_, status)| status);
    let Some(tab) = model.window_mut(window).map(|w| &mut w.tabs[index]) else {
        return false;
    };
    if tab.status == status {
        return false;
    }
    tab.status = status;
    true
}

/// Show `surface` and make the tab's title and status those of that pane.
/// Every pane switch goes through here: assigning them one at a time left the
/// tab on the old pane's title whenever the new one had none.
pub fn follow_pane(model: &mut Model, surface: SurfaceId) -> bool {
    let Some(window) = model.window_of_surface(surface) else {
        return false;
    };
    let Some(index) = tab_of_surface(model, surface) else {
        return false;
    };
    let title = model
        .terminal
        .get(surface)
        .map(|host| host.title.clone())
        .filter(|title| !title.is_empty())
        .unwrap_or_default();
    let Some(tab) = model.window_mut(window).map(|w| &mut w.tabs[index]) else {
        return false;
    };
    let mut changed = tab.mru != Some(surface);
    tab.mru = Some(surface);
    if tab.title != title {
        tab.title = title;
        changed = true;
    }
    changed
}

/// Drop every 7501 record of `surface` and the OSC title its program set,
/// then show what is left. A prompt, a RIS and a 7577 clear all land here:
/// each means the program that reported is gone, so the root goes with its
/// nested records and the title falls back to the shell's.
pub fn reset_program_text(model: &mut Model, surface: SurfaceId) -> bool {
    let records = model
        .pane_program
        .get_mut(&surface)
        .is_some_and(crate::model::PaneProgram::reset);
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

pub(crate) fn next_ids(model: &Model) -> (u32, u32) {
    let mut leaf = 0;
    let mut mark = 0;
    for window in model.window_ids() {
        for tab in model.window(window).into_iter().flat_map(|w| &w.tabs) {
            walk(&tab.root, &mut |one| {
                leaf = leaf.max(one.id.0);
                mark = mark.max(one.mark);
            });
        }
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
        model.terminal.focus_shown_id().expect("shown surface")
    }

    /// A cd in a pane changes the caption cwd and flags a strip redraw;
    /// without the flag the strip would show the stale path until something
    /// else repaints it.
    /// The bell dot is answered by looking at the tab: selecting it clears.
    #[test]
    fn selecting_a_tab_clears_its_bell_dot() {
        let mut model = host();
        open(&mut model, 0);
        let s0 = surface_of(&model.window(0).unwrap().tabs[0]).unwrap();
        model.terminal.get_mut(s0).unwrap().bell = true;
        // open() left the new tab active; selecting tab 0 answers the bell.
        assert!(select(&mut model, 0, 0));
        assert!(!model.terminal.get(s0).unwrap().bell, "the dot stayed");
    }

    #[test]
    fn a_cwd_change_flags_a_chrome_redraw() {
        let mut model = host();
        open(&mut model, 0);
        let active = model.active(0);
        let surface = surface_of(&model.window(0).unwrap().tabs[active]).unwrap();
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
        assert_eq!(
            model.cwd_seen.get(&surface).map(String::as_str),
            Some("/var")
        );
    }

    #[test]
    fn a_profile_group_joins_its_tabs_and_only_theirs() {
        let mut model = host();
        let profile = model.config.default_profile_name().to_owned();
        model.config.profile_mut(&profile).unwrap().group = Some("work".to_owned());
        open(&mut model, 0);
        open(&mut model, 0);
        let (first, second) = {
            let tabs = model.window(0).unwrap().tabs.clone();
            (tabs[tabs.len() - 2].group, tabs[tabs.len() - 1].group)
        };
        assert_eq!(first, second, "both tabs join the group");
        assert!(first.is_some());
        let id = first.unwrap();
        assert_eq!(
            model
                .window(0)
                .unwrap()
                .tab_groups
                .iter()
                .find(|g| g.id == id)
                .map(|g| g.label.as_str()),
            Some("work")
        );
        // A profile without a group stays ungrouped.
        let mut model = host();
        open(&mut model, 0);
        assert_eq!(model.window(0).unwrap().tabs.last().unwrap().group, None);
    }

    #[test]
    fn a_status_report_updates_the_tab_in_its_own_window() {
        let mut model = host();
        // A second window whose only tab holds a surface of its own, at the
        // same index as a tab in the first window.
        let foreign = 9999;
        let tab = Tab {
            title: String::new(),
            profile: model.config.default_profile_name().to_owned(),
            root: Node::Leaf(Leaf {
                id: LeafId(9),
                surface: foreign,
                mark: 0,
                cols: 80,
                rows: 24,
            }),
            focused: LeafId(9),
            group: None,
            window: None,
            window_name: None,
            fit: None,
            status: None,
            mru: None,
        };
        let other = model.open_window(tab, 38.0);
        model.pane_program.insert(
            foreign,
            model::PaneProgram {
                status: Some(TabStatus {
                    title: String::new(),
                    subtitle: String::new(),
                    indicator: "running".to_owned(),
                    color: None,
                    detail: String::new(),
                }),
                ..Default::default()
            },
        );
        assert!(refresh_status(&mut model, foreign));
        assert!(
            model.window(other).unwrap().tabs[0].status.is_some(),
            "the report's own window missed it"
        );
        assert!(
            model.window(0).unwrap().tabs[0].status.is_none(),
            "a same-index tab in another window took the status"
        );
    }

    fn active_surface(model: &Model) -> SurfaceId {
        let active = model.active(0);
        surface_of(&model.window(0).unwrap().tabs[active]).expect("active tab surface")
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
            window_name: None,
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
            .focus_primary_mut()
            .unwrap()
            .surface
            .inject_output(b"\x1b]7;file:///tmp/inherited\x07");
        assert_eq!(inherited_cwd(&model, 0).as_deref(), Some("/tmp/inherited"));

        model.config.settings.inherit_cwd = false;
        assert_eq!(inherited_cwd(&model, 0), None, "the setting turns it off");
        model.config.settings.inherit_cwd = true;

        let active = model.active(0);
        model.window_mut(0).unwrap().tabs[active].group = Some(TabGroupId(3));
        assert_eq!(
            inherited_cwd(&model, 0),
            None,
            "tmux owns its panes' directory"
        );
    }

    #[test]
    fn open_adds_and_selects_a_new_tab_with_its_surface() {
        let mut model = host();
        assert_eq!(model.window(0).unwrap().tabs.len(), 1);
        let first = shown(&model);
        assert!(open(&mut model, 0));
        assert_eq!(model.window(0).unwrap().tabs.len(), 2);
        assert_eq!(model.active(0), 1);
        let second = shown(&model);
        assert_ne!(second, first);
        assert_eq!(active_surface(&model), second);
        assert_eq!(model.terminal.len(), 2);
    }

    #[test]
    fn select_switches_active_tab_and_shown_surface() {
        let mut model = host();
        open(&mut model, 0);
        open(&mut model, 0);
        let s0 = surface_of(&model.window(0).unwrap().tabs[0]).unwrap();
        let s1 = surface_of(&model.window(0).unwrap().tabs[1]).unwrap();
        let s2 = surface_of(&model.window(0).unwrap().tabs[2]).unwrap();
        assert_eq!(shown(&model), s2);
        assert!(!select(&mut model, 0, 2));
        assert!(select(&mut model, 0, 0));
        assert_eq!(model.active(0), 0);
        assert_eq!(shown(&model), s0);
        assert!(select(&mut model, 0, 1));
        assert_eq!(shown(&model), s1);
        assert!(!select(&mut model, 0, 99));
    }

    #[test]
    fn a_click_on_the_active_tab_keeps_the_selection_and_a_missing_tab_does_nothing() {
        let mut model = host();
        open(&mut model, 0);
        let active = model.active(0);
        assert!(click_tab(&mut model, 0, active, &mut Tx::default()));
        assert_eq!(model.active(0), active, "the selection moved");
        let other = if active == 0 { 1 } else { 0 };
        assert!(click_tab(&mut model, 0, other, &mut Tx::default()));
        assert_eq!(model.active(0), other, "the click did not select");
        assert!(!click_tab(&mut model, 0, 99, &mut Tx::default()));
        assert_eq!(model.active(0), other);
    }

    #[test]
    fn a_new_tab_beside_a_grouped_tab_follows_the_whole_run() {
        let mut model = host();
        let profile = model.config.default_profile_name().to_owned();
        model.config.profile_mut(&profile).unwrap().group = Some("work".to_owned());
        open(&mut model, 0);
        open(&mut model, 0);
        model.config.profile_mut(&profile).unwrap().group = None;
        assert!(select(&mut model, 0, 1));
        open(&mut model, 0);
        let tabs = &model.window(0).unwrap().tabs;
        assert_eq!(tabs.len(), 4);
        assert_eq!(tabs[1].group, tabs[2].group, "the group's run split");
        assert!(tabs[1].group.is_some());
        assert_eq!(tabs[3].group, None, "the new tab joined the group");
        assert_eq!(model.active(0), 3, "the new tab is not the selected one");
    }

    #[test]
    fn select_digit_is_one_based_and_cycle_wraps() {
        let mut model = host();
        open(&mut model, 0);
        open(&mut model, 0);
        assert!(!select_digit(&mut model, 0, 0));
        assert!(select_digit(&mut model, 0, 1));
        assert_eq!(model.active(0), 0);
        assert!(select_digit(&mut model, 0, 3));
        assert_eq!(model.active(0), 2);
        assert!(cycle(&mut model, 0, 1));
        assert_eq!(model.active(0), 0);
        assert!(cycle(&mut model, 0, -1));
        assert_eq!(model.active(0), 2);
        assert_eq!(
            shown(&model),
            surface_of(&model.window(0).unwrap().tabs[2]).unwrap()
        );
    }

    #[test]
    fn closing_a_tab_before_active_keeps_selection_and_surface() {
        let mut model = host();
        open(&mut model, 0);
        open(&mut model, 0);
        let s1 = surface_of(&model.window(0).unwrap().tabs[1]).unwrap();
        let s2 = surface_of(&model.window(0).unwrap().tabs[2]).unwrap();
        assert_eq!(model.active(0), 2);
        close(&mut model, 0, 0, &mut Tx::default());
        assert_eq!(model.window(0).unwrap().tabs.len(), 2);
        assert_eq!(model.active(0), 1);
        assert_eq!(surface_of(&model.window(0).unwrap().tabs[0]).unwrap(), s1);
        assert_eq!(shown(&model), s2);
    }

    #[test]
    fn closing_active_tab_selects_a_valid_tab_and_shows_it() {
        let mut model = host();
        open(&mut model, 0);
        open(&mut model, 0);
        let s0 = surface_of(&model.window(0).unwrap().tabs[0]).unwrap();
        let s2 = surface_of(&model.window(0).unwrap().tabs[2]).unwrap();
        assert!(select(&mut model, 0, 1));
        close(&mut model, 0, 1, &mut Tx::default());
        assert_eq!(model.window(0).unwrap().tabs.len(), 2);
        assert!(model.active(0) < model.window(0).unwrap().tabs.len());
        assert_eq!(shown(&model), active_surface(&model));
        assert!(shown(&model) == s0 || shown(&model) == s2);
        let active = model.active(0);
        close(&mut model, 0, active, &mut Tx::default());
        assert_eq!(model.window(0).unwrap().tabs.len(), 1);
        assert_eq!(model.active(0), 0);
    }

    #[test]
    fn open_with_profile_records_profile_and_falls_back_for_unknown() {
        let mut model = host();
        model.config.ensure_profile("Work").font_size = Some(16.0);
        assert!(open_with_profile(&mut model, 0, "Work"));
        let active = model.active(0);
        assert_eq!(model.window(0).unwrap().tabs[active].profile, "Work");

        assert!(open_with_profile(&mut model, 0, "Missing"));
        let active = model.active(0);
        assert_eq!(
            model.window(0).unwrap().tabs[active].profile,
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
        assert!(open_with_profile(&mut model, 0, "Work"));
        let second = (
            model.font_size,
            model.cell_points,
            model.palette.name.clone(),
        );
        assert_eq!(second.0, 20.0);
        assert_eq!(second.2, "Dracula");
        assert!(select(&mut model, 0, 0));
        assert_eq!(
            (
                model.font_size,
                model.cell_points,
                model.palette.name.clone()
            ),
            first
        );
        assert!(select(&mut model, 0, 1));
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
        assert!(open_with_profile(&mut model, 0, "Remote"));
        let active = model.active(0);
        assert_eq!(
            model.window(0).unwrap().tabs[active].profile,
            model.config.default_profile_name()
        );
    }

    #[test]
    fn show_active_resyncs_shown_surface_to_focused_tab() {
        let mut model = host();
        open(&mut model, 0);
        let s0 = surface_of(&model.window(0).unwrap().tabs[0]).unwrap();
        model.set_active(0, 0);
        let s1 = surface_of(&model.window(0).unwrap().tabs[1]).unwrap();
        model.terminal.show_focus(s1);
        assert_ne!(shown(&model), s0);
        show_active(&mut model, 0);
        assert_eq!(shown(&model), s0);
    }

    #[test]
    fn a_tab_starts_without_a_status() {
        let model = model::init();
        assert_eq!(model.window(0).unwrap().tabs[0].status, None);
    }

    /// The followed pane owns the tab's title, with no title when it has
    /// none: the old pane's name must not linger on the tab.
    #[test]
    fn following_a_pane_takes_its_title_or_drops_the_old_one() {
        let mut model = host();
        open(&mut model, 0);
        let s0 = surface_of(&model.window(0).unwrap().tabs[0]).unwrap();
        let s1 = surface_of(&model.window(0).unwrap().tabs[1]).unwrap();
        model.terminal.get_mut(s1).unwrap().title = "other".to_owned();
        assert!(follow_pane(&mut model, s1));
        assert_eq!(model.window(0).unwrap().tabs[1].title, "other");
        model.terminal.get_mut(s1).unwrap().title.clear();
        assert!(follow_pane(&mut model, s1));
        assert_eq!(
            model.window(0).unwrap().tabs[1].title,
            "",
            "a pane without a title clears the old one"
        );
        assert_eq!(
            model.window(0).unwrap().tabs[0].title,
            "rune-term",
            "the other tab is untouched"
        );
        let _ = s0;
    }
}
