# Vertical tab list (Brave-style tab selector)

A caret button next to the `+` in the tab strip toggles a vertical panel
listing the window's tabs, so a long strip stays usable without horizontal
scrolling. Brave's vertical tabs are the model.

The list is built first as a plain element, then hosted in a popover. Search
and a strip-less vertical mode come later, on the same list.

## Stages

1. **The list.** `vertical_tabs(model, window) -> El`: one row per tab, no
   search, no popover. A pure function of the model, testable on its own.
2. **The popover.** A caret button in the strip, `Window.vertical_tabs_open`,
   and the list inside a rune-kit `Popover`.
3. **Vertical mode.** A tab style that mounts the same list as the window's
   only tab list, replacing the strip. Not planned here yet.
4. **Search.** A field over the list filtering by title and caption. Not
   planned here yet.

## UX, stages 1 and 2

- The strip's trailing slot holds the caret (chevron down when closed, up
  when open) before the existing `+`. Both plain and grouped strips.
- The panel is a rune-kit `Popover` anchored to the caret
  (`Placement::BottomEnd`, small gap), about 320 pt wide, height-capped and
  scrollable (`popover::fit_scroll`).
- A row, in strip order: leading status dot (the tab status colour, or the
  bell), title, the caption (`host: cwd`) as description, and a trailing
  close `IconButton` (`CLOSE` glyph). The active tab's row is `selected`.
- Click a row: the same path as a strip tab press, `tabs::select` then
  `tabs::focus_active`, and close the panel.
- The row's close button: `tabs::close_tab`, as the strip's `×` does, so a
  session or a running program still gets its confirmation. The panel stays
  open.
- Esc or a click outside closes the panel (`Popover::on_close`).

## State

Per window, on `model::Window` (not process-global):

- `vertical_tabs_open: bool`

## Layout notes

- The `+` is `new_tab_button` (`chrome.rs`): a square keyed `tab-new` whose
  width `tab_widths` reserves through `new_tab_width`. The caret adds its own
  width to that reservation; the grouped strip's trailing column is
  `col().w(tab_h)` and has to widen for two buttons.
- Row close goes in `ListRow::trailing`, not `trailing_accessory`: the
  accessory is inside the row's press trigger, so a press on the × would
  also select the tab.

## rune-kit at the pin (7327a8767)

- `Popover` (`rune_kit::Popover`, overlays/overlay.rs): `new(key).trigger(el)
  .open(bool).on_close(..).width(..).child(..).build(k, &mut layer)`.
- `popover::anchored` and `popover::fit_scroll` (overlays/popover.rs).
- `ListRow` (containers/list_row.rs): `new(title).description(..).leading(..)
  .trailing(..).selected(..).on_press_tx(..).build(k)`.
- `IconButton` (controls/actions.rs); glyphs in `k.glyph`:
  `CHEVRON_DOWN`, `CHEVRON_UP`, `CLOSE`. The bell is `crate::icons::BELL`.

`List`/`ListItem` is not used: an item carries only a label, a group, a
selected flag and a press action, with no description or trailing slot, so
it cannot draw the row above.

In `chrome::view` the popover's floating layer is appended like the other
overlays: the strip builder takes `&mut Vec<El>` and returns the anchor,
then `root.children(layer)`.

## Work items

1. `chrome.rs`: `vertical_tabs(model, window) -> El` and its row builder.
2. `Window`: `vertical_tabs_open: bool`.
3. `chrome.rs`: caret button beside `new_tab_button` in both strip
   builders, the width reservation, and the popover layer in `chrome::view`.
4. Tests (headless `Runtime`, as the strip tests do): caret opens and
   closes the panel; a row press selects that tab and closes it; the row's
   × closes the tab through `close_tab`.

## Not in scope

- Search over the list.
- Vertical mode (the list as the only tab list).
- Dragging tabs to reorder from the panel (the strip drag already reorders).
- Pinning tabs (Brave's pinned section).
- A keyboard chord for the panel; the caret button is the entry point.
