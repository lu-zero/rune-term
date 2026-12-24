# Pane daemon: own local panes outside the app (proposed)

| | |
|---|---|
| Author | _draft for review_ |
| Date | 2026-12-24 |
| Status | **Proposed (v2) — both reviews folded in, decisions D1–D6 answered** |
| Scope | Replace the keeper handover (`pty-handover.md`) with a daemon that owns local panes' ptys *and* screens; the app attaches and mirrors, the way mux panes already work |

## 1. Problem

Local shells die with the app, so a keeper process was built to hold their
ptys across restarts (`pty-handover.md`). The keeper holds the *bytes*, not
the screen: the screen crosses the process boundary as an ANSI dump written
at quit and replayed into a fresh surface at adopt. That encoding is
interpreted by a parser whose behavior depends on width, so every transfer
invariant is fragile:

- The dump now preserves the cursor row and cleared-screen shape, carries
  its own dimensions, writes tab-stop cells as blanks instead of re-expanded
  `'\t'`, and has round-trip and reflow regression tests.
- The handover flushes the pty to the grid dimensions before snapshotting,
  replays at the transmitted dump dimensions, and seeds the adopted link's
  cached winsize from the pty's actual winsize. The last point matters
  because `PtyLink::resize` skips the write when the requested size equals
  its cache; caching the dump dimensions instead could silently leave live
  output formatted at a different width than the reflowed grid. Regression
  tests cover the dump-versus-pty mismatch.

Root cause: the authoritative screen lives in the *window* process, so at
quit it must cross a process boundary through a lossy encoding. The keeper
paid the cost of a daemon (extra process, fd passing, wire protocol) without
the benefit: the state never stops moving.

## 2. References (read, with line refs)

- **iTerm2 multiserver** — the original request (`pty-handover.md`): shells
  owned by a separate daemon survive the app; the next instance reattaches.
- **tern** (`../tern`): one session daemon per user owns pty *and* one
  authoritative screen per pane, parsed on a single loop
  (`app/tern/src/daemon/mod.rs:1,24-25`). Attach transfers **structured
  protobuf snapshots** of the grid (`lib/term/src/screen/snapshot.rs:1,147`),
  scrollback as pre-packed pages, then incremental output. The far end
  answers the program's queries (`lib/term/src/pty.rs:19-23`, query handling
  around `lib/term/src/pty.rs:2038-2070`). Resize hits screen and pty in the
  same loop step (`daemon/server.rs` resize handling, `daemon/server/pane.rs`
  `Pane::resize`). Kitty graphics are first-class with placement tracking and
  a mirror relay (`lib/term/src/screen/graphics.rs:1`). It keeps the last
  layout a window sent as opaque JSON for the next window
  (`app/tern/src/daemon/mod.rs:33-34`) and upgrades a live daemon either by
  `exec` plus a handoff file (`app/tern/src/daemon/server/handoff.rs:1-32`)
  or, on macOS, by a successor process (`app/tern/src/daemon/server/successor.rs:1-30`).
  Engine + daemon ≈ 200k lines.
- **rmux** (`../rmux`): same owner model, tmux-control-mode compatible, but
  attach transfers output streaming plus JSON scene metadata, kitty graphics
  are **passthrough only** with no placement tracking
  (`crates/rmux-core/src/input/state_machine.rs:153`), and OSC 5522 is
  absent. ~970k `.rs` lines in total (`rmux-server` alone ~540k). Its sizing
  policy lives in `crates/rmux-server/src/handler/attach_support.rs` and
  `attach_support/resize_policy/`. Rejected as a dependency for native panes
  on parity.
- **tmux/rmux control mode as rune-term uses it today** — proven byte pipe:
  "control mode pipes pane output back through `%output` and pane input
  straight to the pty, so no mux passthrough work is needed"
  (`docs/todo/status.md` item 30, proven live for mode 5522 in tmux 3.8 and
  rmux). The app keeps a full term-vt mirror surface per mux pane fed by the
  output stream (`rune-term/src/mux.rs:1060`) and reports pane size in cells
  (`mux.rs:1`).
- **Agent remote host** — `docs/todo/agent.md` phase 4 ("Local PTY host") is
  this same feature from the remote side; see section 10.

## 3. Proposed architecture

A **pane daemon** owns each local pane's pty *and* term-vt screen. The app
attaches as a client and keeps its existing mirror surface per pane — the
same shape mux panes already use. Tabs, splits, layout and chrome stay in the
app; the daemon knows only panes and the last layout handed to it.

### 3.1 Ownership, lifecycle and permissions

- **One daemon per user** (tern's model), not one keeper per window. The
  first window starts it detached on demand; it exits when no window is
  attached and no pane is live. Several rune-term instances share it; each
  says hello with its window key and gets its own panes, as tern does
  (`daemon/mod.rs` doc comment).
- **All native panes go through the daemon from spawn**, with no flag (D4).
  The opt-in becomes a quit-time retention policy: keep or kill the panes
  when the last window quits.
- **macOS permissions follow the daemon.** TCC grants (Full Disk Access,
  Local Network) follow the process that is responsible for a program, which
  is the one that spawned it (`tern/app/tern/src/daemon/server/successor.rs:16-24`).
  Shells the daemon spawns get the daemon's identity, so the daemon must
  live in the app bundle with the same signing identity, or run as a launch
  agent (tern does both: launchd `AGENT` when running from the bundle,
  `daemon/mod.rs:1-25`). This is why "spawn-on-demand child of rune-term"
  (D3's original recommendation) was rejected: it also loses the build
  identity on an app update while shells live.
- **Upgrade:** the daemon stays until its last shell exits, or it upgrades
  itself like tern: `exec` a newer image and take everything back from a
  handoff file (`handoff.rs`), and on macOS hand over to a successor process
  (`successor.rs`). `hello` carries a protocol version from v1 so a mismatched
  app can refuse or downgrade explicitly.

### 3.2 Query ownership

The daemon is the pane's real terminal, so it answers the program's queries:
DA, OSC 10/11 colours, cell-size queries (CSI 14t/16t/18t), and kitty
graphics replies (`OK`). The app's mirror keeps `set_answers_off(true)`
(`rune-term/src/mux.rs:1725`, and again on relink at `mux.rs:1935`) and
sends the daemon its palette and pixel metrics when it attaches. This is what
makes the "like control mode" claim true: tmux answers those queries today.

Constraints found while reading the code:

- `term-vt` is built **without** its `pty` feature everywhere (root
  `Cargo.toml:56`, `rune-term/Cargo.toml:53-59`). Parser replies route
  through `RioEvent::PtyWrite` to `delegate::deliver`
  (`term-vt/src/lib.rs:479-492`), gated by `answers_off` at line 481.
- `TextAreaSizeRequest` (CSI 14t/16t/18t) is declined today
  (`term-vt/src/lib.rs:382-388`), so the daemon needs a term-vt hook to answer
  cell-size queries at all.
- Clipboard reads stay with the app. They already bypass `answers_off`
  (`term-vt/src/lib.rs:366-368` → `selection.rs` → `Surface::send`), so no
  split of `answers_off` is needed: the daemon's screen must leave clipboard
  read replies unanswered, and the app sends the reply bytes as input. The
  paste grant lives in the app (`rune-term/src/selection.rs`).

### 3.3 Attach transfer and state block

- Client sends `hello {protocol_version, window_key}`, then `attach {pane,
  cols, rows, px_w, px_h}` and the palette/pixel metrics.
- Daemon resizes screen *and* pty to those dims in one loop step, then
  redraws the screen as an ANSI stream at those dims (`term-vt`
  `serialize()`, already round-trip tested at equal width), then streams live
  output. Dump width equals replay width **by construction**.
- `serialize()` alone is **not** the full terminal state. It carries both
  screens, cells/SGR/OSC 8 links/marks, WRAPLINE rows, scroll region, charsets
  G0–G3, the kitty keyboard stack and the final cursor. It does **not** carry
  mouse tracking, bracketed paste, app cursor/keypad, focus reporting, DECSC
  saved cursor, tab stops, cursor style, titles, graphics placements or the
  scroll offset. The attach handshake must therefore carry an explicit state
  block: mode bits, title, status, scroll offset, and a hold for synchronized
  output (a redraw taken mid-frame is torn; the daemon must send the last
  complete frame, as tern's snapshot does). The app applies it in the
  proven order of `open_adopted` (`rune-term/src/delegate.rs:966-984`):
  modes first, then dump, then offset, then title and status, so a replayed
  mode sequence cannot duplicate the kitty keyboard stack.
- The daemon should send output bytes to the client before parsing them, so
  its parser adds no latency on the typing path.

### 3.4 Resize ordering

Mirror and daemon stay identical only if both apply a resize at the same
point in the byte stream. The mirror must resize when it sees the daemon's
`resized` marker *in the stream*, exactly as `follow_sizes`
(`rune-term/src/mux.rs:1073-1093`, called from `mux.rs:1037`) does for tmux
panes. That costs one round trip per resize: app reports cells, daemon
resizes screen+pty in its loop, daemon emits `resized`, mirror resizes when it
parses it. rmux does not trust both sides to reflow identically either: it
sends a fresh keyframe on resize (`crates/rmux-sdk/src/events/recovery.rs`,
`PaneRecoveryRebaseReason::Resize`). Keeping that as a fallback for drift is
cheap.

### 3.5 Input and terminal modes

Input bytes come from the app, encoded from its mirror's mode state
(`pane_input::deliver`, `rune-term/src/pane_input.rs:339-401` →
`surface.key()` → `delegate.output`), and are passed straight to the pty.
The daemon's screen tracks the same modes from the same bytes. Do **not** set
`set_legacy_ctrl(true)` on daemon mirrors: that exists only because tmux may
drop CSI u (`mux.rs:1719-1721`). The named-key special case in
`pane_input.rs:379-392` does not apply to daemon panes either.

### 3.6 Layout and process queries

- **Layout survives in the daemon.** The keeper's fields line already carries
  window, index, tab tree, leaf, active, title, subtitle, offset and profile
  (`handover.rs:270-434`); the daemon must keep receiving the layout the app
  pushes whenever it changes, so the next window (or the same window after a
  crash) gets it back. Tern keeps the last structure as opaque JSON
  (`daemon/mod.rs:33-34`). This also lets layout survive a crash, which the
  current clean-quit-only handover cannot do. Note: `handover.rs:304-307`
  currently forces `saved_window = 0`, while `status.md` says tabs return to
  their windows; keep that gap in the parity list.
- **The app still needs master-fd queries.** `running()` for close
  confirmation, `foreground_process_name`, foreground path and cwd sync all
  read the master today (`rune-term/src/link.rs:206-237`). Have the daemon
  dup the master to the app over `SCM_RIGHTS` (the keeper's `send_fd` already
  exists) for ioctl/proc queries only, never for reading.

### 3.7 Robustness

- **Slow client:** a stalled app must not stall the shells. Stop reading the
  pane's pty when the client queue is full (tern's rule) or drop the backlog
  and send a fresh redraw (rmux's `Lag`).
- **Synchronized output:** redraw on attach must come from a complete frame.
- **Memory:** every pane keeps two scrollbacks, one in the daemon and one in
  the mirror. Tern compresses the daemon's copy. Accept and document, or
  compress later.
- **Resize while detached:** daemon reflows its screen at attach dims before
  redraw; exact by construction.
- **Multiple instances:** each app instance has its own window key and gets
  its own panes and layout, as tern does (`daemon/mod.rs` doc comment).

## 4. Protocol sketch (private, minimal — D1)

Length-framed messages over the unix socket, versioned from v1:

- client → daemon: `hello {protocol_version, window_key}`,
  `spawn {pane, argv, cwd, env, profile, cols, rows}`, `attach {pane, cols,
  rows, px_w, px_h, palette}`, `resize {pane, cols, rows, px_w, px_h}`,
  `input {pane, bytes}`, `detach {pane}`, `close {pane}`,
  `layout {window_key, json}`, `ack_mode {pane, mode, title, status, offset}`
  (whatever the app owns that the daemon does not).
- daemon → client: `welcome {protocol_version, panes with dims}`,
  `spawned {pane, pid, master_fd}` (fd via `SCM_RIGHTS`), `redraw {pane,
  cols, rows, ansi, state block}`, `output {pane, bytes}`, `resized {pane,
  cols, rows}` (the ordering marker; see 3.4), `exited {pane, status}`.

The env in `spawn` must come from the client, not from the daemon's own
environment: a daemon from an older build must not leak its environment into
shells. Sequence numbers are deliberately dropped: on a local socket the
stream is ordered within one connection, and every reconnect starts with a
full redraw anyway (the lesson already recorded in `docs/todo/agent.md`:
"a stream cannot resume from a sequence: each one opens with a rebase").

## 5. Feature parity plan

| Feature | How it flows | Status |
|---|---|---|
| Text/styles/links/cursor/scrollback | mirror parses the output stream; attach redraw via `serialize()` | proven by existing round-trip tests |
| Cleared-screen shape | same | regression test exists |
| Terminal modes (mouse, paste, focus, app cursor/keypad) | state block at attach; mirror parses live sequences | `serialize()` does not carry them (section 3.3) |
| Kitty keyboard stack | carried by `serialize()` and the state block, applied in the `open_adopted` order | verify no duplicate stack on attach |
| Cell-size queries (CSI 14t/16t/18t) | daemon answers; needs a term-vt hook | declined today (`term-vt/src/lib.rs:382-388`) |
| DA / OSC 10-11 colours | daemon answers from the palette the client sends | new |
| OSC 52 / OSC 5522 clipboard | request flows out in the stream; the app answers with input bytes straight to the pty | proven through control mode today (`status.md` item 30) |
| Kitty graphics (APC_G placements) | mirror parses placements itself, as today; attach drops placements | no SIGWINCH at same size, so redraw-after-attach is NOT a recovery path; tern-style relay only if a concrete failing case appears |
| IME | committed text as input bytes | unaffected |
| Synchronized output (2026) | mirror parses it; daemon holds the last complete frame for redraw | verify live |
| Alt screen, scroll offset | mirror state; offset in the attach state block | offset is not in `serialize()` |
| Layout (tabs, splits, active, title, status) | daemon stores the last layout pushed; next window restores it | survives crashes too |
| `running()`, process name, cwd | master fd dup'd to the app for ioctl/proc queries | needs explicit implementation |

## 6. What gets deleted when this lands

- `rune-term-keeper`'s quit-time dump protocol: stdin dump + ring + fields
  line + ack, `hand_over_fd`, `connect_and_adopt`, `Adopted`.
- `delegate::handover_all`'s serialize-at-quit, `open_adopted`'s replay,
  `PtyLink::flush_size`, the `cols`/`rows` keeper fields, and the `refresh()`
  winsize nudge (the daemon resizes; the shell redraws on SIGWINCH).
- The title/status restore from keeper fields (`delegate.rs:973-984`) is
  replaced by the attach state block; the daemon must carry both.
- `term-vt::serialize()` **stays** — it becomes the attach-time redraw.
- `pty-handover.md` marked superseded by this document; `status.md` item 23
  text updated; `rune-term.md` crate boundaries updated in the same change.

## 7. Phases

0. **Decisions** — D1–D6 answered in section 8. The D6 interim fix is already
   applied so the shipped keeper stops drifting while phase 1 is built.
1. **Daemon skeleton** — one pane, one client: spawn pty, term-vt screen,
   reader loop, socket, hello protocol version, attach handshake with dims
   and state block, resize-then-redraw, output streaming, input passthrough,
   detach-keeps-state. App integration behind a flag; native pane as daemon
   client with a mirror surface. Acceptance: quit/relaunch restores content
   exactly, resize while detached, cleared-screen shape, alt screen.
2. **Parity passes** — one live test per row of section 5; fix or document
   each gap. Rewrite the handover tests (16 in `handover.rs`, plus the
   adopted-link tests in `link.rs` and `delegate.rs`) against the daemon.
3. **Hardening and lifecycle** — slow-client policy, reconnect, stale
   sockets, daemon idle exit, multi-client policy, per-user singleton,
   launch agent / bundle deployment, upgrade via exec+handoff and macOS
   successor, crash behavior (daemon crash hangs up panes — same as a tmux
   server crash; document).
4. **Deletion** — section 6, plus doc updates in the same change.

## 8. Decisions (D1–D6): answers after review

- **D1 protocol: private minimal (section 4).** No tmux control-mode server
  in v1; rmux's server alone is ~540k lines and its semantics are not the
  minimal thing we need. Control-mode compatibility can be added later only
  if rmux interop is wanted.
- **D2 attach transfer: ANSI redraw at attach dims after resize-first, plus
  an explicit state block.** The redraw reuses `serialize()`, is exact by
  construction at the resized width, and — unlike binary snapshots — tolerates
  build skew between app and daemon, which is the normal case across an app
  update. Structured snapshots remain an option for a future simultaneous
  different-width mirror. `hello` carries a protocol version regardless.
- **D3 lifecycle: per-user singleton daemon** (tern's model), started on
  demand by the first window, shared by every window of the user, exiting
  when no window is attached and no pane is live. On macOS it must run from
  the app bundle with the same signing identity or as a launch agent, because
  TCC grants follow the process that spawns the shells. Upgrade by exec +
  handoff file, and on macOS by a successor process, as tern does.
- **D4 opt-in: all native panes through the daemon from spawn.** Keeping a
  per-link opt-in would require the old quit-time transfer to move a running
  pane into the daemon; instead, opt-in becomes "keep panes after the last
  window quits" versus "hang them up".
- **D5 graphics on attach: defer the tern-style image relay.** The earlier
  assumption that a SIGWINCH triggers a redraw at attach is wrong: the kernel
  raises SIGWINCH only on an actual size change, and scrollback images are
  never redrawn. Document that placements are lost on attach, and revisit
  with a concrete failing case. On attach the daemon should nudge a refresh
  (the current `refresh()` trick) rather than rely on a resize signal.
- **D6 interim bug: fixed now instead of left to the daemon.** The shipped
  keeper is what runs until phase 1 lands. `open_adopted` now seeds the
  adopted `PtyLink`'s cached winsize from the pty's actual winsize
  (`ad.winsize`, read with `winsize_of(fd)` at adoption) rather than the dump
  dimensions plus the old pty pixels, so `PtyLink::resize`'s equality
  early-return compares against the pty's reality. Regression test:
  `adopting_does_not_resize_the_pty_to_the_dump_dimensions` in
  `delegate.rs`.

## 9. Risks

- **Invasive app migration:** native panes' `PtyLink` input/output path
  (`link.rs`, `delegate.rs`) is deeply wired; the daemon client replaces it.
  Mitigation: phase 1 behind a flag, mux-pane code path as the template.
- **Two parsers must agree:** daemon screen and app mirror parse the same
  bytes at the same width with the same engine — deterministic, but any
  divergence (bug, version skew) shows up as mirror corruption. Ordered
  resizes, protocol versioning, redraw-on-reconnect and a fresh keyframe on
  drift bound the damage.
- **IPC latency on input:** local unix socket; control mode today is already
  acceptable in this app — measure in phase 1.
- **Daemon crash kills panes** (SIGHUP): same blast radius as a tmux server
  crash; document, do not engineer around in v1.
- **macOS TCC / LaunchAgent:** daemon identity must match the app's, or users
  lose Full Disk Access / Local Network for their shells. This shapes
  deployment from day one.
- **Two scrollbacks in memory:** daemon and mirror both hold history.

## 10. Non-goals and related work

- **Not** a general-purpose multiplexer: no copy mode, no command language,
  no daemon-owned tab/split layout beyond storing the app's layout handoff,
  no web sharing, no remote access (`rune-term-agent` roaming, `status.md`
  item 23, stays separate).
- Replacing the tmux/rmux integration: those tab groups stay exactly as they
  are; the daemon only backs *native* panes.
- **Reconciliation with `docs/todo/agent.md`:** its phase 4 ("Local PTY
  host") is this same feature from the remote-agent side
  (`docs/todo/agent.md:101-115`): the agent holds the shells and the UI
  reattaches over a local socket. The two documents should merge: the daemon
  wire format belongs in `term-roam`, and the daemon should reuse
  `term-roam`'s lifecycle logic (`HELLO_WAIT`, `UNREACHED_LINGER` linger
  timer, constant-time token check in `term-roam/src/server.rs:21,24,82-87`
  and `term-roam/src/lib.rs:72-74`). Note `term-roam` is today only a QUIC
  byte bridge to `tmux -C` with a `kill_on_drop(true)` tmux child
  (`term-roam/src/server.rs:138-143`), safe only because tmux holds the
  state; it holds no screen state of its own.
