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

Synced to `dev` at `6fc63df0` on 2026-11-30 (454 commits past `53d1d339`).
Notable additions: #2754 (browser keys, clipboard copy ack, TextEdit
multi-caret), #2810 (`Tx::hold_frame`), #2777 (`Tx::window_maximized`),
#2895 (vsync opt-out honoured on every desktop platform), #2838
(`work_area`, clamped resize), #2876/#2878 (min/max size, aspect ratio
while resizing), #2906 (`WindowHandle::display`), #2917
(`El::directional_focus`), #2921 (`modal_wheel_outside` on menus and
fields), #2923 (`Cx::press_on_return`), #2924 (per-window pointer mode),
#2925 (rune-kit `SplitPane`/`SplitAxis`), #2911 (rune-notify permission
APIs), #2880 (`Runtime::elements_at*` picking), #2919 (`App::on_power`).
None is required by the current build. No commit answers #2543: dev still
has no TabStrip group support.

## Drafted, not sent

- [`tab-strip-groups.md`](./tab-strip-groups.md): rune-kit's `TabStrip` has no
  tab groups, so rune-term keeps its own strip for tmux sessions.
- A compositor for shared windows. At the pin, `App::compositor` is taken by
  the primary window's host only; a window opened with
  `Tx::open_shared_window` / `App::shared_window` runs with `comp: None`, so
  its `El::effect` slots are never painted and a terminal pane would be
  blank. rune-term wants either a `SharedWindowSpec::compositor` (one per
  shared window, sharing the app's `wgpu::Device`) or an effect relay from a
  shared window to the primary's compositor, plus the frame's window key on
  `compose::Frame` (today only `Cx`/`Tx` expose `window_key`; `Runtime::core`
  is crate-private) so the compositor can draw the window it is rendering.
  Until then rune-term keeps one OS window; the model side (per-window shown
  surface, view state, event routing) is already in place.

## On the pin

The build uses `anomalyco/rune` branch `dev` directly, at `6fc63df0`
(2026-11-30; `Cargo.lock` is gitignored, so the pin lives in the lockfile
and the last sync commit). The input, IME, menu and rune-kit APIs all live
there. The `lu-zero/rune` branches `rune-term-kit`, `physical-key-text`
and `rune-term-input` are left as they were; nothing here builds against
them.
