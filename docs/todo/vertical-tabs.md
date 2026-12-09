# Vertical tab list (Brave-style tab selector)

A caret button next to the `+` in the tab strip toggles a vertical panel
listing the window's tabs, so a long strip stays usable without horizontal
scrolling. Brave's vertical tabs are the model: a panel under the strip with
a search field and one row per tab.

## UX

- The strip's trailing slot holds two buttons: the caret (chevron down when
  closed, up when open) and the existing `+`. Both plain and grouped strips.
- The panel is a rune-kit `Popover` anchored to the caret button
  (`Placement::BottomEnd`, small gap), about 320 pt wide, height-capped and
  scrollable (`Popover::fit_scroll`).
- Panel contents, top to bottom: a search `TextInput`, then the tab rows in
  strip order. In the grouped style, group labels are section headers
  (`ListItem::group`) with their tabs under them; collapsed groups list all
  their tabs anyway — the panel is the way to reach a hidden tab.
- A row: leading status dot (tab status colour, or the bell), title, the
  caption (`host @ cwd`) as description, trailing close `IconButton`
  (`CLOSE` glyph). The active tab's row is `selected`.
- Click a row: `tabs::select(model, window, index)` + `reveal`, then close the
  panel. Close button: `tabs::close(model, window, index, tx)`, panel stays
  open. Esc / click outside closes it (`Popover::on_close`).
- Search filters rows by title and caption as you type.

## State

Per window, on `model::Window` (not process-global):

- `vertical_tabs_open: bool`
- `tab_search: rune::TextEdit` — the panel's search field.

## rune-kit at the pin (7327a8767): all present, no ask needed

- `Popover` (`rune_kit::Popover`, overlays/overlay.rs): `new(key).trigger(el)
  .title(..).child(..).open(bool).on_close(..).build(k, &mut overlays)`;
  `popover::anchored(k, content, anchor_key, Placement::BottomStart, gap)`;
  `Popover::fit_scroll(rows)`; `Placement` from `rune_kit::Placement`.
- `List` / `ListItem` (containers/list.rs): `item(..).selected(..).on_select(..)
  .group(..).search(&TextEdit, placeholder).active(..).build(k)` — the search
  field is built in.
- `ListRow` (containers/list_row.rs): `new(title).description(..).leading(..)
  .trailing_accessory(..).selected(..).on_press_tx(..).build(k)`.
- `IconButton` / `icon_btn` (controls/actions.rs); glyphs in `k.glyph` /
  tokens/glyphs.rs: `CHEVRON_DOWN`, `CHEVRON_UP`, `CLOSE`, `SEARCH`, `PLUS`.
- `TextInput` + `rune::TextEdit` for the search field.
- Scrolling: `El::scroll(ScrollSpec)` as in the settings profiles list.

In `chrome::view` the popover's floating layer is appended like the other
overlays: `Popover::build(k, &mut layer)` then `root.children(layer)`.

## Work items

1. `Window`: add `vertical_tabs_open: bool`, `tab_search: TextEdit`.
2. `chrome.rs`: caret button beside `new_tab_button` in both strip builders;
   `vertical_tabs_panel(model, window, p) -> Option<El>` building the popover.
3. `chrome::view`: collect the popover layer and append it.
4. Row actions: select+close panel on press; close tab on the row's x.
5. Tests (headless `Runtime`, as the strip tests do): caret opens/closes the
   panel; clicking a row selects that tab; the row's x closes it; search
   filters; grouped mode lists group headers and hidden tabs.

## Not in scope

- Dragging tabs to reorder from the panel (the strip drag already reorders).
- Pinning tabs (Brave's pinned section).
- A keyboard chord for the panel; the caret button is the entry point.
