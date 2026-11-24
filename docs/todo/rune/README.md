# Pending in Rune

What rune-term would like from `anomalyco/rune`. Rune does not take pull
requests: a change is asked for in an issue, with the commit on the fork
linked. Nothing here is committed to Rune from this tree.

## Sent

- [#250](https://github.com/anomalyco/rune/issues/250): `PhysicalInput::Key`
  should carry the platform text and the modifiers it consumed. The fork has
  it as `f27b5264` and `73d6b8db` on branch `rune-term-input`.
- [#1169](https://github.com/anomalyco/rune/issues/1169): Option as Alt should
  name the key, left, right or both. The fork has it as `a3cfa698`.
- [#1173](https://github.com/anomalyco/rune/issues/1173): menu bar submenus,
  and an action that knows which item fired, so the Session menu can list
  sessions. Closed on 2026-11-24 by
  [#1944](https://github.com/anomalyco/rune/pull/1944) (`acd383bda`):
  `MenuItem::submenu` and `MenuItem::with_action` are on dev, and our rebased
  fork has them.
- [#393](https://github.com/anomalyco/rune/issues/393): modifier changes while
  the pointer is still. Closed as completed on 2026-11-24: `App::on_modifiers`
  and `WindowSpec::on_modifiers`
  ([#240](https://github.com/anomalyco/rune/pull/240)) already report held
  changes while stationary, and rebuilding the view with `.cursor(...)`
  re-applies the cursor without pointer movement.

## Following

- [#106](https://github.com/anomalyco/rune/issues/106): `El::on_focus_change`,
  so a pane sees focus that Rune moves. Not ours. The fork's `3265158e` (a
  text field that runs on blur, now `0b316b20`) is related and has not been
  offered there.

## Drafted, not sent

- [`tab-strip-groups.md`](./tab-strip-groups.md): rune-kit's `TabStrip` has no
  tab groups, so rune-term keeps its own strip for tmux sessions.

## On the fork

rune-term builds against `lu-zero/rune` branch `rune-term-input`: current Rune
`dev` at `8810cc13` and four commits. The old `physical-key-text` branch is
left as it was; rebasing it onto today's dev conflicted with Rune's input and
window refactors, so the features were reimplemented on a fresh branch.
