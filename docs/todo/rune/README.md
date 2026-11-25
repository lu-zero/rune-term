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

- [#106](https://github.com/anomalyco/rune/issues/106) closed on 2026-11-24:
  `El::on_focus_change` and `El::on_focus_within_change` landed in #1985
  (`fbae5a68a`), which is in our base. The tab strip does not use them yet.
- [#2288](https://github.com/anomalyco/rune/issues/2288) and
  [#2289](https://github.com/anomalyco/rune/issues/2289) are closed: #2290
  (`Select::fill`, `Select::menu_width`) and #2295 (`TextInput::on_blur`)
  merged, with fixes #2296 and #2303 on `dev`. The fork patch was dropped;
  the build now uses mainline `dev`.

Since our base, dev also added #2310 (`QuitResponse` and
`App::on_quit_request`), #2339 (default Open Link and Copy Link menu),
#2291 (`TabStrip::breaks`), #2317/#2335 (content-sized overlays), #2319
(`ResizeSync`) and #2330 (`GpuLossPolicy`). None is required by the current
build.

## Drafted, not sent

- [`tab-strip-groups.md`](./tab-strip-groups.md): rune-kit's `TabStrip` has no
  tab groups, so rune-term keeps its own strip for tmux sessions.

## On the pin

The build uses `anomalyco/rune` branch `dev` directly: the input, IME, menu
and rune-kit APIs all live there. The `lu-zero/rune` branches
`rune-term-kit`, `physical-key-text` and `rune-term-input` are left as they
were; nothing here builds against them.
