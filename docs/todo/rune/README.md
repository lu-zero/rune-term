# Pending in Rune

What rune-term would like from `anomalyco/rune`. Rune does not take pull
requests: a change is asked for in an issue, with the commit on the fork
linked. Nothing here is committed to Rune from this tree.

## Sent

- [#250](https://github.com/anomalyco/rune/issues/250): `PhysicalInput::Key`
  carries the platform text and the modifiers it consumed. Closed upstream;
  no patch needed.
- [#1169](https://github.com/anomalyco/rune/issues/1169): Option as Alt names
  the key. Closed upstream as `El::ime_option_as_alt_mode(OptionAsAlt)`;
  no patch needed.
- [#1173](https://github.com/anomalyco/rune/issues/1173): menu bar submenus,
  and an action that knows which item fired, so the Session menu can list
  sessions. Closed on 2026-11-24 by
  [#1944](https://github.com/anomalyco/rune/pull/1944) (`acd383bda`):
  `MenuItem::submenu` and `MenuItem::with_action` are on dev; no patch needed.
- [#393](https://github.com/anomalyco/rune/issues/393): modifier changes while
  the pointer is still. Closed as completed on 2026-11-24: `App::on_modifiers`
  and `WindowSpec::on_modifiers`
  ([#240](https://github.com/anomalyco/rune/pull/240)) already report held
  changes while stationary, and rebuilding the view with `.cursor(...)`
  re-applies the cursor without pointer movement.

## Following

- [#106](https://github.com/anomalyco/rune/issues/106): `El::on_focus_change`,
  so a pane sees focus that Rune moves. Not ours. The fork's `3265158e` (a
  text field that runs on blur) is related and has not been offered there.
  The three rune-kit APIs rune-term still needs were asked upstream as
  [#2288](https://github.com/anomalyco/rune/issues/2288) (select fill and menu
  width) and [#2289](https://github.com/anomalyco/rune/issues/2289) (text input
  blur).

## Drafted, not sent

- [`tab-strip-groups.md`](./tab-strip-groups.md): rune-kit's `TabStrip` has no
  tab groups, so rune-term keeps its own strip for tmux sessions.

## On the fork

Since 2026-11-25 Rune's dev supplies the input, IME and menu features. The
pin is `lu-zero/rune` branch `rune-term-kit`: current Rune `dev` at
`0cb24bbe` plus one commit adding `Select::fill`, `Select::menu_width` and
`TextInput::on_blur`, which rune-term still uses. The earlier
`physical-key-text` and `rune-term-input` branches are left as they were.
