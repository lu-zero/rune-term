# Tern comparison

A survey of [`../tern`](https://github.com/stencil-labs/tern) (Stencil's terminal
stack) against this tree, taken on 2026-12-20 by six parallel read-only agents,
one per lens: dependencies, structure, ideas, VT core, rendering, input and
sessions.

This is a living document. Checkbox items are candidates, not commitments:
unchecked means "worth evaluating", and an item that is adopted or rejected is
recorded in [`status.md`](./status.md) or deleted here. New findings are
appended to the checklists as deeper dives run.

## The two projects at a glance

| | rune-term | Tern |
| --- | --- | --- |
| Shape | ~23 capability crates around one app | One monorepo; a few large libs and a huge app |
| Terminal core | [`rio-vt`](https://github.com/lu-zero/rio), a patched fork | Own, in-house: `stencil-term` (~95k lines) |
| View | `term-grid` (wgpu pass) + Rune window | `stencil-termview` over `stencil-ui` |
| GPU | Hand-written wgpu pipelines | `stencil-gfx`, a shared retained 2D renderer |
| Fonts | `fontique`, `rustybuzz`, `swash`, `skrifa` | `stencil-text`: `fontdb`, `harfrust`, `skrifa` |
| Platform | `cfg`s in the app, `term-vt`, `term-atlas` | `stencil-platform`, one crate |
| Edition | 2021, resolver 2 | 2024, resolver 3, pinned nightly |
| Lints | justfile runs `clippy -D warnings` | `[workspace.lints]` pedantic/nursery, `clippy.toml` bans, `rustfmt.toml` |
| Persistence | Keeper process handover of live PTYs | Session daemon + versioned snapshots |
| Mux | tmux/rmux control mode mapped to tabs/splits | Native daemon sessions, tmux as one client |

The single biggest structural fact: rune-term does not own its VT core, and
Tern does. Everything downstream follows from that: Tern can shape snapshot
formats, parser limits, search over cold pages and kitty quirks in-tree;
rune-term pays a fork and patch burden for the same reach, in exchange for
upstream work on Rio's parser and storage.

## Lens notes

### Dependencies

Both track the same healthy foundations (`skrifa`, `tiny-skia`, `ruzstd`,
`png`, `rustls` + ring, `rcgen`, `tokio`, `serde`). Divergences worth naming:

- Tern has `thiserror` and `tracing`; rune-term declares neither.
- Tern pins exact versions, vendors ten patched crates and tunes profiles;
  rune-term uses git revs and has no profiles or lint policy.
- Tern's feature rule: unions only in `[workspace.dependencies]`, members never
  select features. rune-term lets members add features (`arc_lock`,
  `send_guard`, `serde/rc`) and forwards font features per crate.
- rune-term reaches macOS text through legacy `core-text`/`core-graphics`/
  `core-foundation`; Tern uses the `objc2-*` family.

### Structure

- rune-term splits by capability: `term-vt`, `term-host`, `term-input`,
  `term-atlas`, `term-font`, `term-grid`, `term-mux`, `term-roam`,
  `term-control`, plus the keeper/agent/ctl processes. Seams are sharp and
  primitives are publishable (`term-font`, `term-atlas`, font data).
- Tern splits by product surface: `stencil-term` owns VT, PTY, screen, keys,
  clipboard, shell integration; `stencil-termview` is presentation; the app
  (677k lines) folds the session daemon in.
- `term-host` says "no rendering backend" in its doc, yet imports `rune::wgpu`
  in `term-host/src/render.rs`.
- Tern centralizes OS code in `stencil-platform`; rune-term scatters `cfg`s.
- Tests: Tern has per-crate tests, goldens and workspace `bench/`; rune-term has
  three test files and no benches.

### Features and ideas

Tern-only: the Surface Protocol, command lenses, block-first mux, daemon
sessions with multi-client presence, predictive echo, Luau plugins, shell
integration for eight shells, OSC 5522 clipboard and OSC 5113 transfer, OSC 72
drag and drop, accessibility, i18n, recording.

rune-term-only: sixel and iTerm2 images beside kitty, OSC 52 denied by default,
tmux control mode as the UI's own tab/split tree, keeper PTY handover, adaptive
theme pairs with an in-app editor.

Shared with different philosophies: mux (Tern prefers its own blocks,
rune-term mirrors tmux), persistence (live PTYs vs snapshots), graphics
(breadth vs depth), headless (doc shots vs a deterministic harness with 1,093
goldens).

### VT core

- rune-term: Rio's Williams parser, Alacritty-style ring storage, 10k lines
  resident, ANSI-replay serialization, upstream selection/search. Thin in-tree
  tests; most coverage is upstream.
- Tern: from-scratch parser with explicit limits, 24-byte cells with NEON
  printing, paged and compressed scrollback with landmarks, an 889-line
  streaming reflow engine, protobuf snapshots with page-incremental history,
  mark-based search that never mutates cold pages, and heavy in-file tests
  (parser 27, OSC 37, CSI 29, selection 25, reflow 22, pty 66, surface 78).
- rune-term tricks Tern lacks: background-only cells encode color inline and
  skip style-table lookups; rows are recycled through a free pool on resize;
  the OSC inline buffer is a bounded 2 KiB with a cap.

### Rendering

- rune-term hand-writes the pipelines: fullscreen background from packed `u32`
  cells, instanced glyph quads, separate image and solid passes, two frames in
  flight with alternating slabs and retry on a glyph miss.
- Tern builds a retained scene into `stencil-gfx`, which brings page-granular
  atlas LRU on growable texture arrays, per-element paint stamps and 128px GPU
  damage tiles.
- Tern's vector box-drawing/powerline (snapped to device pixels, mask cache)
  beats atlas bitmaps baked at one cell size; its five underline styles with
  skip-ink and independent color beat one straight style.
- rune-term's full-atlas `reclaim()` on exhaustion forces a full re-upload;
  Tern's page LRU avoids the flash.
- Tern does contrast in color space (OKLCH tints, WCAG clamping); rune-term
  plumbs `min_contrast` but hardcodes 0.

### Input, PTY and sessions

- Keyboard: both do legacy + modifyOtherKeys + kitty. Tern models kitty flags
  as a per-screen stack (`CSI = > < ? u`); rune-term passes a flag set, with a
  mux workaround keeping Ctrl chords as C0 bytes.
- Mouse: Tern adds URXVT, SGR-pixel and pointer-leave; rune-term has X10,
  normal, button, any-motion, SGR and UTF-8.
- Paste: rune-term blanks all control bytes; Tern only strips embedded paste
  terminators.
- PTY: rune-term runs three blocking threads per pane over `teletypewriter`;
  Tern runs one process-wide `poll(2)` poller with an outbox that backpressures
  pastes and keeps clipboard answers atomic, plus a real ConPTY backend.
- Sessions: rune-term hands PTYs to a keeper at exit and adopts them next run,
  delegating durable state to tmux; Tern's daemon owns panes permanently,
  attaches/detaches windows and restores from snapshots after a crash.

## Checklist

### Dependencies and build

- [ ] **`thiserror` for shared error types** - rune-term has no common error
  type; already in the lock transitively.
- [ ] **`tracing` + a subscriber** - no logging facade at all today.
- [ ] **`tempfile` and `criterion` dev-deps** - only `png` is a dev-dep now.
- [ ] **`objc2-*` bindings** - replace legacy `core-text`/`core-graphics`/
  `core-foundation` if macOS bindings are touched.
- [ ] **Workspace lint policy** - `[workspace.lints]`, `clippy.toml`,
  `rustfmt.toml`; the justfile is the only gate today.
- [ ] **Profiles** - dev opt-level, release LTO/CGU tuning; none defined.
- [ ] **Exact pinning + vendored patches where needed** - currently git revs
  and loose semver.

### Structure

- [ ] **`term-render` adapter** - move `rune::wgpu` out of `term-host` so its
  "no rendering backend" claim holds (`term-host/src/render.rs`).
- [ ] **A platform crate** - collect the `cfg`s now in the app, `term-vt` and
  `term-atlas` (Tern's `stencil-platform` is the model).
- [ ] **Workspace `bench/` and goldens** - no benches, three test files today.
- [ ] **Keep the design + status doc pair** - `rune-term.md` and `status.md`
  make drift reviewable; Tern has an mdBook instead.

### VT core

- [ ] **Paged, compressed scrollback with landmarks** - hot tail + cold pages,
  packer threads, per-page landmarks so surfaces/prompt bars need no unpacking
  (`../tern/lib/term/src/screen/scrollback.rs`, `pack.rs`). Today: resident ring.
- [ ] **Binary, versioned snapshots** - protobuf screen/history with
  page-incremental history instead of ANSI replay
  (`../tern/lib/term/src/screen/snapshot.rs`). Keep the replay export too.
- [ ] **Streaming reflow engine** - logical-line rewrap across scrollback and
  grid, wide-char safe, prompt marks kept (`../tern/lib/term/src/reflow.rs`).
- [ ] **Explicit kitty width rules** - segmenter + regional-indicator rule +
  FE0F/FE0E handling + cluster cap (`../tern/lib/term/src/width.rs`).
- [ ] **Mark-based search over cold pages** - virtual markers evaluated at draw
  time (`../tern/lib/term/src/screen/marks.rs`).
- [ ] **Keep the background-only cell tags** - color inline in the cell word,
  no style lookup for erased regions; Tern pays a packed `Style` per cell.
- [ ] **Row free-pool on resize** - recycle rows instead of reallocating.
- [ ] **Bounded OSC inline buffer** - 2 KiB inline, heap spill, 64 MiB cap.

### Rendering

- [ ] **Atlas page LRU on growable texture arrays** - replace whole-atlas
  `reclaim()` (`../tern/lib/gfx/src/atlas.rs`).
- [ ] **Vector box/powerline drawing** - snapped to device pixels with a mask
  cache instead of bitmaps baked at one cell size
  (`../tern/lib/termview/src/boxdraw.rs`, `powerline.rs`, `shape.rs`).
- [ ] **Full underline styles** - double, curly, dotted, dashed, independent
  color, skip-ink (`../tern/lib/termview/src/paint.rs`).
- [ ] **Tile-granular damage tracking** - 128px tiles end-to-end instead of
  row flags + full repack (`../tern/lib/gfx/src/damage.rs`).
- [ ] **Contrast in color space** - OKLCH tints, WCAG clamping; `min_contrast`
  is plumbed but hardcoded 0.
- [ ] **Keep the packed-cell background pass** - one fullscreen draw for all
  cell backgrounds (`term-grid/src/grid.wgsl`).
- [ ] **Keep the double-buffered slabs + retry** - simple guard against
  in-flight frame races and one-frame glyph dropouts.

### Input, PTY and sessions

- [ ] **One poller + outbox PTY model** - a single `poll(2)` thread for all
  panes, input backpressure, atomic clipboard packets; replaces three threads
  per pane (`../tern/lib/term/src/pty/port.rs`, `poller.rs`).
- [ ] **ConPTY backend** - Tern has one, including APC rewriting for ConPTY's
  input parser (`../tern/lib/term/src/pty/conpty*`).
- [ ] **Kitty key-flag stack** - per-screen push/pop/query semantics
  (`../tern/lib/term/src/keys.rs`).
- [ ] **Terminator-only paste sanitizing** - strip embedded `ESC[201~`
  repeatedly instead of blanking every control byte
  (`../tern/lib/term/src/keys.rs`).
- [ ] **URXVT and SGR-pixel mouse** - plus pointer-leave reporting.
- [ ] **Protocol-as-state-machine layering** - clipboard, transfer and resume
  parse to actions; policy stays with the embedder
  (`clipboard.rs`, `transfer/`, `resume.rs`).
- [ ] **OSC 7577 program resume** - authenticated resume with per-terminal
  tokens (`../tern/lib/term/src/resume.rs`).
- [ ] **Shell integration injected at spawn** - for zsh, bash, fish,
  PowerShell, xonsh, nushell, WSL; we only ship user-installed snippets.

### Ideas and features

- [ ] **Surface Protocol study** - in-band semantic UI over APC; deep dive
  running, findings to be appended here.
- [ ] **Predictive echo / held typing** - mosh-style local echo for remote
  panes (`../tern/lib/termview/src/predict.rs`, `typing.rs`).
- [ ] **Command lenses** - divert OSC 133 output into a native view while
  keeping raw bytes (`../tern/app/tern-lens`).
- **Keep, we are ahead here:** sixel + iTerm2 graphics breadth,
  tmux-control-mode-as-UI, OSC 52 denied by default, keeper handover as a
  lightweight persistence option.
