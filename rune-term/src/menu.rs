//! The menu bar: Settings in the app menu, and a Session menu that acts on
//! the selected tab and offers what the muxers and the hosts do, built from
//! the same tree as the pane's menu.

use std::time::{Duration, Instant};

use rune::{MenuItem, Tx};

use crate::model::Model;
use crate::mux::MenuTree;

/// How long a Session menu's tree stands before it is rebuilt from the
/// listings. A shape change rebuilds at once, so the menu greys with the
/// selected tab right away. The listings themselves are re-asked on a
/// slower cadence the mux owns.
const REBUILD: Duration = Duration::from_millis(250);

/// What the Session menu greys out, from the selected tab.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Shape {
    grouped: bool,
    window: bool,
    lost: bool,
}

pub(crate) fn shape(model: &Model) -> Shape {
    let index = model.active(0);
    let group = model.tab(0, index).and_then(|tab| tab.group);
    let lost = group.is_some_and(|id| model.tab_group(0, id).is_some_and(|group| group.lost));
    Shape {
        grouped: group.is_some(),
        window: !lost && crate::mux::window_of(model, 0, index).is_some(),
        lost,
    }
}

/// Puts the menu that fits the selected tab and the session listings in the
/// menu bar, when either changed. Between rebuilds a poll costs a shape
/// check and two timestamps.
pub(crate) fn sync(model: &mut Model, window: crate::model::WindowId) {
    let shape = shape(model);
    let (changed, due) = match model.window(window) {
        Some(win) => (
            !win.menu_shape.as_ref().is_some_and(|(had, _)| *had == shape),
            win.menu_built.is_none_or(|built| built.elapsed() >= REBUILD),
        ),
        None => return,
    };
    if !changed && !due {
        return;
    }
    let now = Instant::now();
    crate::mux::refresh_listings(model);
    let tree = crate::mux::session_tree(model);
    if let Some(win) = model.window_mut(window) {
        win.menu_built = Some(now);
    }
    let same = model.window(window).is_some_and(|win| {
        win.menu_shape
            .as_ref()
            .is_some_and(|(had, had_tree)| *had == shape && *had_tree == tree)
    });
    if !changed && same {
        return;
    }
    let Some(handle) = &model.terminal_handle else {
        return;
    };
    match handle.set_menu(items(shape, &tree)) {
        Ok(()) => {
            if let Some(win) = model.window_mut(window) {
                win.menu_shape = Some((shape, tree));
            }
        }
        Err(err) => eprintln!("rune-term: could not set the menu: {err}"),
    }
}

fn items(shape: Shape, tree: &[MenuTree]) -> Vec<MenuItem<Model>> {
    // A menu acts on the window the user is looking at. The menu bar has no
    // `Tx` to ask, so the primary window's selected tab is the one shown.
    let at = 0;
    let mut items = vec![
        MenuItem::new("Settings…", |model, _| crate::settings_ui::open(model))
            .key_equivalent("cmd+,".parse().expect("a shortcut")),
    ];
    for section in tree {
        items.push(menu_item(section).menu("Session"));
    }
    fn session(
        title: &str,
        action: impl Fn(&mut Model, &mut Tx) + Send + Sync + 'static,
    ) -> MenuItem<Model> {
        MenuItem::with_action(title, action).menu("Session")
    }
    items.push(MenuItem::separator().menu("Session"));
    items.push(
        session("Hide Window", move |model, tx| {
            let active = model.active(at);
            crate::tabs::close(model, at, active, tx)
        })
        .enabled(shape.window),
    );
    items.push(
        session("Close Window", move |model, tx| {
            let active = model.active(at);
            crate::tabs::kill_window(model, at, active, tx)
        })
        .enabled(shape.window),
    );
    items.push(
        session("Reconnect", move |model, _| {
            let active = model.active(at);
            crate::mux::reconnect(model, at, active)
        })
        .enabled(shape.lost),
    );
    items.push(MenuItem::separator().menu("Session"));
    items.push(
        session("Detach Session", move |model, tx| {
            let active = model.active(at);
            crate::mux::detach(model, at, active, tx)
        })
        .enabled(shape.grouped),
    );
    items.push(
        session("Save as Profile…", move |model, _| {
            let active = model.active(at);
            crate::mux::ask_profile_name(model, at, active)
        })
        .enabled(shape.grouped),
    );
    items
}

/// One menu-bar leaf: press runs its id, as the pane menu would.
fn leaf(id: &str, label: String, enabled: bool) -> MenuItem<Model> {
    let captured = id.to_owned();
    MenuItem::with_action(label, move |model: &mut Model, tx: &mut Tx| {
        if let Some(rest) = captured.strip_prefix("show-window:") {
            if let Some(at) = crate::mux::show(model, rest) {
                crate::tabs::reveal(model, at, tx);
            }
        } else {
            let window = crate::model::window_id(tx.window_key()).unwrap_or(0);
            crate::mux::menu_action(model, window, &captured);
        }
    })
    .id(id.to_owned())
    .enabled(enabled)
}

/// The tree as menu-bar items. Its ids are the pane menu's, so an entry acts
/// as it does there.
fn menu_item(tree: &MenuTree) -> MenuItem<Model> {
    match tree {
        MenuTree::Item { id, label, enabled } => leaf(id, label.clone(), *enabled),
        // The native item has no badge, so the marker joins its label.
        MenuTree::Marked {
            id,
            label,
            mark,
            enabled,
        } => leaf(id, format!("{label} ({mark})"), *enabled),
        MenuTree::Separator => MenuItem::separator(),
        MenuTree::Submenu {
            label,
            enabled,
            items,
        } => MenuItem::submenu(label.clone(), items.iter().map(menu_item)).enabled(*enabled),
    }
}
