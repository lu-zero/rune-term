# Status

[`rune-term.md`](./rune-term.md) is the plan. This page is how far this tree
has got. `[x]` is in this tree. `[~]` is partial. `[ ]` is not started.
The numbers are that plan's.

The public-item documentation sweep is recorded in
[`docs-pass.md`](./docs-pass.md).

## In this repository

- [x] **1. Foundation.** One window, one surface, a tab strip, and the
      headless inject harness.
- [x] **2. term-grid.** The cell pass, the gray atlas, and dirty-row upload.
      The face is the profile's, Maple Mono NF at 14 points by default, and
      a codepoint the face misses is drawn by the macOS cascade, color emoji
      included. An underlined cell, from SGR 4 or a hovered link, gets a
      stroke where the face puts its underline, in the text's color. The
      underline styles (double, curly, dotted, dashed) all draw single.
      Multi-codepoint clusters (flags, ZWJ emoji, modifiers) are shaped with
      rustybuzz against the installed emoji face, or the bundled monochrome
      subset when there is none.
- [x] **5. term-input.** `map_key` copies platform text and `consumed_mods`.
      App chords, scroll chords, and `cell_at` are here. There is no
      US-QWERTY table.
- [x] **7. Wire the grid.** A live `RenderState` feeds the pass.
- [x] **8. Winsize.** The reported size is `cols * cell_px` by
      `rows * cell_px`. A 2 point margin sits outside it. Layout is
      `live_only`. The wrapped-line inject in the plan waits on reflow.
- [x] **9. Input.** Keys, wheel, and mouse reach the focused pane.
      Shift+PageUp and Shift+PageDown scroll. A wheel keeps its
      fractional line.
- [x] **6. Split model.** The tree is in cells. A divider costs one cell.
      `distribute` spends a resize left or top first and will not take a
      leaf's last cell. The view is still one pane.
- [x] **10. Multiple panes.** A tab can hold more than one leaf. Each leaf has
      a surface and an effect mark. A split sizes the leaves from
      `distribute`, and the divider costs one cell. A click on a leaf moves
      focus. Injecting into one leaf does not dirty the other. The compositor
      keeps a grid per pane on screen and draws each leaf's surface in its own
      rect. The focused leaf of a split is framed in the theme's active border.
      The strip shows a coloured dot per pane — inline for one, a vertical
      stack for two or three, and two columns for four — with the most
      recently used one larger and a `+N` marker past the fourth. The tab's
      title and subtitle follow that pane's title and status. In the grouped
      style the label row above an ungrouped tab is `{hostname}: {cwd}` (home
      shortened to `~`); for a local pane the cwd is the foreground
      process's cwd on its pty (`PtyLink::cwd`, no integration needed),
      with OSC 7 taking precedence when the shell sends it; a mux pane has
      no local pty, so there only OSC 7 counts; a change flags a chrome
      redraw (`sync_cwd_chrome`), since the strip repaints only when poll
      reports a change. The fork's OSC 7 host
      check accepts the short or FQDN form either way (macOS bash reports
      \$HOSTNAME short, gethostname returns the FQDN). Search, hover, preedit,
      and images stay on the focused pane.
      Dragging a divider moves it by whole cells, and neither side gives up a
      leaf's last cell. A window resize scales the tree from the layout the
      user left, so each split keeps its proportion; a session's windows get
      the same through `select-layout`. Cmd+D splits right and Shift+Cmd+D
      down, as the pane menu's Split items do; the new pane takes focus. Cmd+W
      and Close Pane close the focused pane, focus goes across its divider,
      and the tab closes with its last pane. On a session tab they kill the
      pane in tmux, and the window with its last pane, as iTerm2 and WezTerm
      do; so does the tab's close button. A session profile set to detach on
      close hides the window instead, still running, as does General's default
      for a profile that does not choose. The group label's menu detaches the
      session. A close that would end a program other than a shell asks first:
      a local pane by its foreground process group, a session's by
      `#{pane_current_command}`. Focus that Rune moves on its own is now
      observable through `El::on_focus_change` (`anomalyco/rune#106`, #1985),
      but the strip does not use it yet.
- [x] **11. Selection and clipboard.** A drag the program did not take
      selects cells. Two clicks select a word and three select a line.
      The copy chord copies that text, and paste calls `Surface::paste`. A
      paste with line breaks asks first only when `confirm_paste` is on (off
      by default); a bracket end always asks. The encoder replaces
      control bytes the tty would act on with spaces. OSC 52 still drops the
      payload and logs its type and length. A clipboard image pastes
      nothing: no program reads an image sequence from its input (iTerm2
      pastes images as a path, base64 text, or an SSH-integration upload),
      so Ctrl+V stays a key and the program reads the clipboard itself.
      The tmux/rmux attach sets `allow-passthrough` for output.
      `OSC 1337;OpenURL` from a program is opened on the terminal's machine.
      The outer-terminal draw is only visible if the
      program echoes the sequence. The
      tint swaps the selected cells. Keys, the wheel, and the pointer
      still address the first pane.
- [x] **12. Scrollback viewport.** A bar beside each pane tracks
      `history_size` and `display_offset`. Dragging the thumb calls
      `Surface::scroll`. The thumb is painted in the compositor, so a
      wheel does not commit the view. The cursor stays hidden while
      the view is in history. Shift+PageUp and Shift+PageDown are
      unchanged. `[settings] scrollback_lines` sets the history cap for
      new panes, with `0` meaning unlimited (memory-bound, like iTerm2);
      `scroll_to_bottom_on_input` optionally pulls the view
      back on output (WezTerm's default, iTerm2's opposite); and
      `scrollbar` picks auto, always or never.
- [x] **13. Search.** Cmd+F (Ctrl+Shift+F off macOS) opens a field
      over the pane. The field takes focus, so a key does not reach
      the shell. `Surface::search` matches are tinted on the viewport
      rows they occupy. A match above the viewport is not drawn.
- [~] **14. IME.** `on_ime` handles preedit/commit/enable/disable, commits
      text to the focused surface, mounts an `ime_cursor` positioned from
      cursor/cell metrics, and overlays preedit text in the grid source at the
      cursor. Preedit overlay handles wide-char display widths/spacers and
      highlights the IME selection byte range. Manual macOS marked-text
      verification and richer clause/caret styling are still needed.
- [x] **15. Kitty images.** Kitty placements are read from `RenderState`,
      uploaded/cached by image stamp, and drawn in z-buckets (under-text and
      over-text) around the grid pass. Headless `graphics` test injects a small
      kitty image and verifies pixels. Sixel/iTerm2 share that snapshot (item 18).
- [~] **16. Settings.** Config loads from and saves to
      `$XDG_CONFIG_HOME/rune-term/` (`config.toml`, `profiles/<name>.toml`,
      `themes/<name>.toml` in WezTerm's color-scheme shape). An unreadable
      file is not overwritten. `settings.adaptive_theme` names a dark scheme
      and a light scheme; a profile theme wins, and the desktop appearance is
      sampled when the pair is used. Defaults/profile font size and theme are
      applied on init and Cascadia Code NF metrics scale with font size. A
      settings window (Cmd+,) opens on its own, built with rune-kit and drawn
      in the terminal's own palette. It has a profiles list and a themes list
      that behave the same: apply, save, revert, duplicate, delete and create,
      with the theme on screen the one the editor is showing. The app menu's
      Settings… (⌘,) opens it. The profile editor splits into General, the
      fields every profile has, and Session, the backend and the fields it
      brings. A General tab, first and where the window
      opens, with no list, holds what is the app's: asking before a close ends
      a program, what closing a session tab does, and whether a right-click
      reaches a program using the mouse; by default it opens the pane's menu,
      as in iTerm2. A profile picks which Option keys are Alt on macOS (left,
      right or both), as iTerm2's do; Rune now provides the per-key setting. The editor shows Name, Author, and Source, then
      Basic beside UI, then ANSI, Cube, and Gray. Those rows stack as the
      window narrows, and the cube flows by group. ANSI is the normal row,
      then the bright row. The cube and the gray ramp are the xterm indexes
      16–231 and 232–255; an edit stores that index, and the xterm color
      removes it. UI is the window chrome. A swatch names itself in a tooltip,
      and clicking one on a custom theme opens the color editor. The config is
      written back and the change is pushed into the running terminal, where a
      font size or family change keeps the grid's cell count and snaps the
      window. The grid draws the profile's family, the regular face of an
      installed one, and the bundled Maple Mono NF when it is not
      installed. The editor picks it from the bundled family and the installed
      monospaced ones, searchable, with `font-picker` over rune-kit's
      `Combobox`. A dark and a light theme with the same base name share one
      list entry, with a pill naming Adaptive, Dark or Light; a paired
      entry has an Adaptive/Dark/Light selector on the left of its action bar:
      Adaptive follows the desktop, either named variant pins one theme. A
      single theme offers Add Light/Dark counterpart, which copies it with the
      other appearance and pairs the two; a custom theme's Appearance field
      flips the metadata. The pane menu's Edit Profile… opens the profiles tab
      on the current pane's profile.
      Pictures: [`docs/config.md`](../config.md). Design:
      [`settings-profiles.md`](./settings-profiles.md). Follow-on:
      [`profiles-ipc-cli.md`](./profiles-ipc-cli.md).
- [x] **17. Box-drawing and braille sprites.** Box drawing, block elements
      (`U+2580–U+259F`), braille, legacy computing sextants/octants, powerline/
      extra separators (`U+E0B0–U+E0BF`, `U+E0D2`, `U+E0D4`), geometric corner
      triangles, and branch drawing glyphs (`U+F5D0–U+F60D`) are rasterized into
      the gray atlas and cached like glyphs, matching the Rio/sugarloaf sprite
      families this tree targets. Other symbols still come from the face or
      cascade.
- [x] **18. Sixel and iTerm2.** Inline placements come from the same
      `RenderState` snapshot as kitty, cached by protocol, id and stamp, and
      drawn in the same z-buckets, inline under kitty at equal z. Headless
      `graphics` tests inject a tiny sixel and a tiny iTerm2 image and verify
      their pixels.
- [x] **19. Hyperlinks and URL opening.** OSC 8 links come from term-vt's
      render state and plain URLs from `Surface::url_at`; OSC 8 wins. The
      hovered link is underlined in the theme's accent, and with Cmd (Ctrl
      elsewhere) held it takes a pointer cursor and a click opens it, before
      selection or mouse reporting see the click.
      - [x] **Opening.** http, https and mailto open; another scheme asks
            first. A link with no scheme, or a `file://` naming another host,
            is refused, as is a drive letter. Web and mail links open through
            Rune's `Tx::open_url`; a confirmed one through `open`,
            `xdg-open`, or `rundll32` on Windows.
      - [x] **Wrapped links.** Hovering underlines every row the link
            occupies. Plain URLs resolve whole from the logical line
            (`url_spans_at` walks the wrap flags), and OSC 8 fragments
            sharing a URI group across rows, stopping at the first row
            without it. The address tooltip sits on the pointer's row.
      - [x] **Where a link goes.** Show the address while Cmd is held, and
            Open Link and Copy Link in the pane's menu.
      - [x] **Holding Cmd still.** `App::on_modifiers` redraws the hovered
            link when Cmd changes and the pointer has not moved.

## Beyond the first plan

These items extend [`rune-term.md`](./rune-term.md). Each links its design.

- [x] **20. Profiles and creation.** The grouped tab style puts a session name above its tabs and a plain `host @ cwd` line above ungrouped tabs; the label row is always shown and only the tab row and band grow when a tab has a subtitle and the two-row layout is needed. Named/default profiles and “open with
      profile”, applied at session/tab/pane creation (settings, shell/cwd/env),
      then a versioned, capability-validated `backend`/target stanza as the
      uniform creation/attach template. Config supports named profile files
      with default-profile resolution/fallback/persistence, and `Profile`
      carries `font_family`/`font_size`/`theme` plus `backend` (default
      `local`), `shell` (program/args), and `cwd` wired into local
      `SurfaceDesc` creation, with a setting for a new tab or split to
      start where the active tab's shell is (OSC 7 or the foreground
      process's cwd; mux panes and tmux keep their own). Tabs record a profile; `open_with_profile`
      (and pane context menu entries) creates a tab for a selected profile,
      falling back to the default for unknown names. The settings window's
      profiles tab views profiles, sets the default, renames, duplicates,
      creates, edits and deletes them, all persisted. A profile whose
      `backend` is `tmux` or `rmux` attaches its `session` (a new one when
      unset), on its ssh `host` when it has one; its tabs take the profile.
      A session tab's menu saves the group as such a profile, and
      `--profile NAME` opens one. The settings window edits the backend,
      and for a session its host and name in place of the shell fields; a
      profile a tab saves reaches its open copy of the config. A profile may
      also declare `group = "name"`: tabs opened with it join the tab group
      labeled "name" (adopted tabs rejoin it after a handover), so local tabs
      lay out like session groups in the grouped style; without the key they
      stay ungrouped. Selecting a tab
      applies its profile's font, size and theme to the window, the chrome
      included. A tab's panes share its profile: a split is whole cells of
      one size. A tab group (a labelled group of
      tabs in the strip) is in the tree, ready for a multiplexer session group.
      Pressing its label collapses it to `name | count` and the selected tab.
      Dragging a tab reorders the strip: a group's tab moves only among that
      group's tabs, and dragging the label moves the group as one block. The
      order is the strip's own, not tmux's. Tearing a tab off into a window
      of its own is not built: one `Model` owns the window's surfaces, PTY
      routes and muxes.
      Design:
      [`settings-profiles.md`](./settings-profiles.md),
      [`profiles-ipc-cli.md`](./profiles-ipc-cli.md),
      [`tear-out.md`](./tear-out.md).
- [~] **21. IPC and automation.** Owner-scoped local control plane
      (versioned, capability-gated): query/events, then create-from-profile /
      focus / close / resize, then input/capture, targeting `it2`-like
      scripting. `term-control` holds the messages, codec and transport, and
      `rune-term-ctl` has info/profiles/tabs queries; the mutation and
      input/capture surface is not built.
      Design: [`profiles-ipc-cli.md`](./profiles-ipc-cli.md).
- [~] **22. CLI, docs, and tooling.** CLI aligned with IPC using `winnow-args`,
      with generated man pages/reference docs; `justfile` for build/test/run and
      install across lean/fat/helper compositions. The CLI and the queries
      above, and generated man pages/reference docs (`just docs-cli`) exist;
      the lean/fat/helper install compositions do not. Design:
      [`profiles-ipc-cli.md`](./profiles-ipc-cli.md).
- [~] **23. Multiplexer-backed sessions.** Explicit session concept and
      backend abstraction (local `term-vt` vs multiplexer), covering create /
      attach / detach / resume, multi-client policy, and remoting/share
      capabilities. tmux first, then rmux; ssh and mosh are raw links. The
      layers, the mapping (session → group, window → tab, pane → leaf) and the
      P0–P4 order are decided. P0 is in: term-vt is built without its `pty`
      feature, and rune-term spawns the shell on a teletypewriter PTY, reads
      it into `inject_output` on a thread, and writes the delegate's `output`
      back to it. The winsize follows the grid. P1 is in: `term-mux` holds the
      layout in cells and the tmux control-mode parser (replies, `%output`,
      window, layout, session and exit notifications, and the layout string),
      tested on tmux 3.4's own output. P3 is partial: `rune-term attach
      SESSION` runs `tmux -C new-session -A` on pipes. The pane menu's tmux
      submenu starts a session, starts one under a name it prompts for
      (attaching it when the name exists), or attaches one the default server
      lists, other than those already attached here. The session is a tab
      group, each window a tab, each pane a surface fed in tmux's order, with
      panes that predate the client redrawn from `capture-pane`. Keys go back
      as `send-keys -H`, except the keys terminfo defines (arrows, Home/End,
      paging, Ins/Del, F1-F12): those go as tmux key names, so the multiplexer
      encodes them for the pane's own TERM, whose `khome`/`kend` need not be
      the client terminal's. The size goes as `refresh-client -C`, and focus as
      `select-window` and `select-pane`. A new tab in the group is
      `new-window`, and the menu splits. Closing a tab hides its window, and
      the menu shows it again from a Hidden Windows submenu, by window index.
      A tab's own menu hides the window, kills it with `kill-window`, or
      detaches the session. tmux exiting closes the group, and a split window
      draws every pane. Dragging a divider sends `resize-pane`, and the tree
      follows the layout tmux reports. A pane takes tmux's size in stream
      order, never from layout, and a resized pane is redrawn from
      `capture-pane`, since this copy's reflow pulls back history tmux does
      not. The pane answers queries tmux already answered
      ([`rio/replies.md`](./rio/replies.md)). rmux speaks the same control
      mode: `attach --rmux SESSION` and an rmux submenu, shown when rmux is
      installed, attach it the same way. `attach --host HOST` runs either on a
      host as `ssh -T -o BatchMode=yes HOST tmux -C …`, each argument quoted
      for the far shell; the group is `session@host`. The menu lists the
      sessions on each host a profile or an open group names, from that host's
      last answer, asked in the background at start and again each time the
      menu opens; one ssh connection asks every program on the host. The menu bar's Session menu starts a session, names one or
      connects to a host, and hides, closes, reconnects, detaches or saves the
      selected tab's; it cannot list sessions, as a menu bar item has no
      submenu in Rune. The menu has Hosts - the local one first, named for
      the machine and holding vibe too, then one entry per host offering both
      tmux and rmux (each program and server it runs), so a host with both is
      listed once, and a Discovered submenu for the mDNS ones, never marked
      offline since their advertisement is the sign they are up - and New
      Tab, a new tab in any profile. A host's program submenu starts a session
      there, named or not,
      and Connect to Host… names a host no profile does, which the menu then
      lists for the rest of the run. A profile's Server, tmux's `-L` name,
      picks a server other than the default, here or on its host; the menu
      lists each such server as it does a host, and `attach --server NAME`
      takes one. `rune-term sessions [HOST]` prints them, and `rune-term
      profiles` the profiles `--profile` opens. A link that drops after
      reaching its session greys its group; the tab menu's Reconnect attaches
      it again into the same tabs, and tmux redraws every pane. Why a link
      failed, ssh's last line when it was ssh, shows in a notice in the
      window, whose own Reconnect acts as the tab menu's does. An attach
      sets `allow-passthrough`, `BROWSER` and `COLORTERM=truecolor` in the
      server's environment (ssh lines also carry `TERM=xterm-256color
      COLORTERM=truecolor` for a server they start, and a client started here
      gets the same pair in its environment: with no TERM the client cannot
      name the terminal and the multiplexer stops answering DA1 and color
      queries itself, forwarding them to rune-term whose answers then land in
      the pane's input). Each mux pane gets its profile's query palette as
      its default foreground and background, but answers nothing itself:
      the multiplexer is the pane's terminal and already answers its
      program's DA, color and other queries, so a second answer from
      rune-term reached the program as input and the shell echoed whichever
      copy it did not read (`Surface::set_answers_off`, set in `open_pane`
      and on relink). Typed input still goes through. A restored session's attach client starts at size zero and the
      per-frame report only covers the focused group, so each unrestored
      group gets a one-time `refresh-client -C` with its first tab's size
      (`report_restored`), or its panes stream no redraws until the tab is
      opened. `report` also resends `refresh-client -C` when the selected
      window/pane changes: even a same-size refresh delivers SIGWINCH to the
      panes, so a program that repaints on resize redraws when its tab is
      opened (a new-window we sent lands on its tab even when the listing's
      active flag lags the notification, `new_window_pending`), the strip
      scrolls the newly active tab into view, and the
      shown window's panes are re-captured (`capture-pane -p -e -N`,
      like a re-shown hidden window, so a restored pane that missed its early
      output is filled when its tab is opened; `-N` keeps trailing cells so
      an edge background survives the capture, and the redraw clears with
      the default background (`\x1b[0m` before `ED`), not a leftover one. A mux pane's ctrl chords keep their legacy C0 bytes even when
      the pane turned kitty mode on (`EncodeContext::legacy_ctrl`, set in
      `open_pane`): a remote tmux without extended-keys does not pass
      `CSI u` through, so ctrl+c and ctrl+shift+enter never reached the
      program. On attach the control client also asks the server's global
      `allow-passthrough`, `focus-events` and `set-clipboard`
      (`request_options` sets each `on` on its own line, then asks each
      back after a `rune-option <name>` marker; a failed set is silent,
      and a reply that names no option is ignored), and only a value still
      wrong or an unknown option raises
      a one-time notice, without a group so it offers no Reconnect. Design:
      [`multiplexer-sessions.md`](./multiplexer-sessions.md).
- [ ] **24. Backend adapters and composition.** Fat/lean packaging (features
      and/or `rune-term-*` helpers) with progressive adapters: local, rmux
      (local), ssh/tmux (wrapper or native), rmux (web-share client), osewa,
      and experimental rmux-roaming/predictive work. Design:
      [`multiplexer-sessions.md`](./multiplexer-sessions.md),
      [`profiles-ipc-cli.md`](./profiles-ipc-cli.md). Roaming, and shells that
      outlive the UI, are `rune-term-agent`: rmux control mode over QUIC
      first, then recovery streams, then a local PTY host. Phase 0, the
      rmux-sdk spike, passed: a keyframe rebuilds a term-vt surface exactly,
      and a stalled reader gets one rebase, not a backlog. Phase 1 is built: a
      profile's Transport, or `attach --roam`, starts `rune-term-agent serve`
      over ssh and reaches control mode over QUIC after. A link that drops
      retries on its own, waiting 1 s and doubling to 32 s, and starts at most
      one new agent until one answers. Tried against an aarch64 Linux host:
      ticket in 0.3 s, a command's round trip 4 ms. The keeper handover
      carries each tab's split shape: a restart rebuilds the tab's tree and
      only the keepers that died drop to their own tab, and the window each
      tab was in, so tabs return to their windows. It also carries the
      tab's title and whole `TabStatus` (as JSON on the keeper's `subtitle=`
      line, with an older keeper's plain text read back as just a subtitle),
      so a kept shell comes back with its state, colour and detail; the
      snapshot is overwritten when a tab clears its text, so a restart does
      not bring back what was dropped. The grid dump carries its own
      dimensions (`cols`/`rows` on the keeper's answer), and the replay
      surface is created at those rather than at the pty's winsize, so a
      winsize trailing the grid cannot garble a restore; the layout reflows
      the grid to the window afterwards. Deployment:
      [`../agent.md`](../agent.md), `just agent-install`. Design:
      [`agent.md`](./agent.md).

- [ ] **25. Session status.** iTerm2's `OSC 21337` carries `status`,
      `indicator`, `status-color` and `detail` fields as `key=value` pairs: a
      tab subtitle, a coloured dot, and longer text for a session-status tool.
      iTerm2's Claude Code integration installs hooks in `~/.claude/settings.json`
      that report working/waiting/idle that way; `it2 session set-status` and
      output-matching Set Tab Status triggers cover programs that do not emit
      it themselves. Show the state on the tab and in a window-wide list, keep
      it through mux sessions, and offer notify-on-status-change with a reveal
      action. The strip shows a subtitle, activity dot and detail tooltip from
      the tab's status. A record's `title` names its tab ahead of the OSC 0/2
      title (the status title shows while it is set, and the subtitle then
      carries the message rather than repeating the name), so a program that
      reports its session name there keeps it through mux sessions. OSC 7501
      reports already feed it (OpenCode and Vibe
      write those: `idle`, `working`, `done`, `blocked:kind=…`). A prompt
      (OSC 133 `A`, which a program's exit brings back), a 7577 `clear` or a
      reset all clear one pane the same way, root record and nested records
      together with its OSC title, so the tab resets when the program exits
      and the 7501 report it sends afterwards is silenced until the next
      prompt or resume record. A tab's title and status always follow one
      pane (the most recently used), assigned together, so switching panes
      cannot leave the previous pane's title behind; a multiplexed window's
      tmux name is kept apart and only shows when no program title does. OSC 21337 still needs a rio-vt parser, and the
      window-wide list is not built. `anomalyco/rune#1173` is fixed upstream
      (#1944), and our fork now carries it, so a menu-bar list can be built.
      The per-pane dots read the pane's shown status, root record or the
      latest nested one, and recolour as it updates.
- [x] **26. Desktop notifications.** `OSC 9; message` and
      `OSC 777;notify;title;body` arrive as pane output, so they work through
      multiplexed sessions too. rio-vt emits `RioEvent::DesktopNotification`,
      term-vt forwards it as `Action::Notification`, and the app posts it
      through `rune-notify` with the surface id and tab title as user info.
      The title and body are kept on the originating pane and shown as an
      in-window toast on every OS. The system post uses Rune's path where it
      exists: Windows gets an AppUserModelID at startup, and on macOS Rune
      posts only from a bundled app (`just bundle`). Rune has no Linux backend,
      so there the window toast is the only surface. Clicking a window toast
      selects its originating tab and pane and dismisses it. The macOS bundle
      is signed ad hoc (the linker's own signature kept the app out of the
      notification system entirely), the app identifier is
      `org.luminem.rune-term`, and the notification delegate is installed at
      startup, so a notification shows while the app is in front; a click on
      a system notification brings the window forward and focuses the surface
      that posted it. The toast wraps its title and gets the body only when
      there is one, and a bare OSC 9 sends its body as the title, as WezTerm
      does. A `notification_handling` policy is not built. A restored
      full-screen pane replays only its screen, not its history, so it comes
      back with nothing to scroll behind the program's own screen.
- [x] **27. Program resume, OSC 7577.** When a spawned pane's environment
      carries `OSC7577_TOKEN` (random, per pane), Vibe reports the command
      that reopens its session and updates it on session, flag or
      working-directory changes; a user-initiated exit sends `clear=1`,
      while SIGTERM, SIGHUP and losing the tty keep the record. rio-vt
      parses the 7501 pair dialect (`:`-separated `key=value`, base64
      `argv` and `cwd`, the program's own `mac` tag) and emits
      `ProgramResume`; term-vt forwards it as an action and the app keeps
      the latest record per pane, dropping it on `clear=1`. The Session
      menu's Vibe submenu lists the logged sessions (their `meta.json`,
      newest 15, skipping ones this window already runs) and opens each
      as `vibe --resume <id>` in a tab whose pane is vibe itself. Running
      a record automatically — the restore path a machine restart wants —
      is not wired: keeper adoption keeps the program alive, so there is
      nothing to resume there, and without a verified mac the recorded
      command is offered, not run. An adopted pane's running shell cannot
      have a token injected, so a Vibe started there after the restart
      reports nothing until a fresh pane. Vibe could serve both ends
      better with a listing subcommand; asked upstream.
- [~] **28. Multiple windows.** A tab set is indexed two ways, by window and
      by position in its strip: `model::Window` holds one window's tabs, tab
      groups, selected tab, titlebar height, and its own overlay/input state
      (search, pop-up, notices, confirmations, strip drag, menu shape), and
      `Model.windows` holds them all as plain data (`BTreeMap<WindowId,
      Window>`), since Rune hands the one app state out per window turn as
      `&mut`, not concurrently. A view draws the window its Rune key names
      (`main`, then `window-N`), with `view_window`; accessors return `None`
      for a closed window rather than falling back to window 0. Each window
      has its own shown surface in the terminal store (`show(window, id)`,
      `shown_id(window)`), so keys, IME and rendering follow the window whose
      turn is running; only the focus-reporting window's shell gets
      `set_focus` reports. Events are applied only in the turn of the window
      that owns them (`Route`: a surface's window, or a mux group's); another
      window's event is put back in the queue, and one whose window is closed
      is dropped. Window sizes are saved per id, and the control socket lists
      every window (`tabs list [--window N]`) and closes one with its OS
      window (`quit --window N`). A keeper carries its tab's window id too,
      but adoption lands every kept tab in the primary window until a second
      window can actually open. Opening a
      second window is still not wired, and cannot be at the pinned Rune:
      shared windows get no `Compositor` (`comp: None` in the shared host), so
      a second OS window could not paint a pane even with a correct model —
      asked for in anomalyco/rune#4903, tracked in [`rune/README.md`](./rune/README.md). Moving a tab between
      windows by drag is not built: the drag is still one window's,
      whole-group or within-group, and its animation pass is pending.

- [x] **29. Vertical tab list.** Brave-style, built in stages. The list is
      `vertical_tabs` (status dot or bell, title, `host: cwd` caption,
      per-row close through `close_tab`), drawn in strip order; the grouped
      style adds a header per group and lists a collapsed group's tabs
      anyway, since the panel is how a hidden tab is reached. A caret beside
      the `+` in both strip builders toggles it per window
      (`Window.vertical_tabs_open`), in a rune-kit `Popover` anchored to the
      caret (`BottomEnd`, 320 pt, `popover::fit_scroll`), whose layer the
      strip appends beside the other overlays. A row press selects the tab
      and closes the panel; the row's close button leaves it open. Vertical
      mode (the list as the only tab list) and search are later stages. The
      pieces exist at the pin (`Popover`, `popover::fit_scroll`, `ListRow`,
      `IconButton`, glyphs `CHEVRON_DOWN`/`CLOSE`), so no Rune ask; `List`
      is not used because its items carry no description or trailing slot.
      Design: [`vertical-tabs.md`](./vertical-tabs.md).
- [x] **30. Kitty clipboard paste events (mode 5522).** A program that sets
      `CSI ? 5522 h` gets a paste as an OSC 5522 listing of MIME types under
      a single-use password instead of injected keystrokes, and reads the
      data back with `OSC 5522;type=read` echoing the password; text goes
      through `deliver_text`, text+image through `on_paste_content` (an image
      alone pastes nothing to a program without the mode). Grants hold 5
      seconds, are single-use, refuse a wrong password, and answer in
      4096-byte DATA chunks written in 64KB slices. `term-vt` names the mode
      (`Surface::paste_events`) and forwards `RioEvent::ClipboardRead` from
      the pinned `for-rune-term-main` rio (the patchset rebased on current
      upstream main). Proven live in five environments:
      a local native tab, SSH to thalia, stock tmux 3.8 and rmux
      control-mode tab groups, and tern — control mode pipes pane output
      back through `%output` and pane input straight to the pty, so no mux
      passthrough work is needed. The maki client is proven against two
      independent terminal sides (this one and tern's, stencil-hq's, built
      for oh-my-pi); this terminal side has so far only answered our own
      client, the oh-my-pi mirror test pending. Clients: the `paste-events`
      branch of `lu-zero/maki`, pinned to `lu-zero/crossterm` `for-maki`
      (OSC input events; upstream PR crossterm-rs/crossterm#1243). Known
      caveat: a sequence whose ESC and introducer arrive in separate
      read-drain cycles (high-latency SSH) can still leak payload bytes as
      keys; local and control-mode writes are covered.
- [ ] **31. Pane daemon for native panes (proposed, under review).** Replace
      the keeper handover with a daemon that owns each native pane's pty
      *and* term-vt screen; the app attaches and keeps its mirror surface,
      the shape mux panes already use. Attach resizes screen+pty to the
      client's dims in one step, then redraws at those dims, so dump width
      equals replay width by construction; input bytes go straight to the
      pty as in control mode today. Deletes the quit-time serialize/replay
      chain (the source of the restore garbling). Root cause
      and references (tern's daemon and snapshots, rmux's parity failures,
      control mode as proven byte pipe) in [`pane-daemon.md`](./pane-daemon.md).
      Two independent reviews folded into the v2 doc; decisions D1–D6 are
      answered there (private protocol, ANSI redraw + state block, per-user
      singleton daemon with launch-agent/TCC constraints, all native panes in
      the daemon from spawn, image relay deferred, interim winsize cache fix
      applied). Supersedes the keeper design of
      [`pty-handover.md`](./pty-handover.md) if confirmed.

## Outside this repository

What Rio still needs, sent and drafted, is [`rio/`](./rio/README.md).
What Rune still needs is [`rune/`](./rune/README.md).

Rune and the crates it vendors (winit, parley_engine, the AccessKit adapters)
come from `anomalyco/rune` pinned at rev `c8f78177a0` (dev as of 2026-12-17),
so every build lands on the same checkpoint; the rune-kit patch was upstreamed in
#2290/#2295 with fixes #2296/#2303, so no Rune patch is needed. Only Rio still
needs `[patch]`: `rio-vt`, `rio-graphics`, `corcovado` and `teletypewriter`
from `lu-zero/rio` branch `for-rune-term`. Rune retired wgpu for its own
`rune-gpu`, which `rune::wgpu` re-exports; term-grid draws through that facade,
so there is one GPU stack.

- [x] **4. Rune paired text.** Upstream closed anomalyco/rune#250:
      `PhysicalInput::Key` carries `text` and `consumed_mods`.
- [x] **Option keys.** Upstream closed anomalyco/rune#1169:
      `El::ime_option_as_alt_mode` takes `OptionAsAlt::Left` or `Right`.
- [ ] **Menu bar submenus.** Upstream closed anomalyco/rune#1173 in #1944
      (`acd383bda`): `MenuItem::submenu` and `MenuItem::with_action` are on
      dev, so the Session menu can list the sessions to attach. Our Rune fork
      was rebased on current dev and has them; the menu still has to be built.
- [x] **Wakeup order and focus reports.** Upstream: the host clears its
      flag before `RenderState::update` (#2053), and `Surface::set_focus`
      reports focus (#2051).
- [ ] **Focus API.** `El::on_focus_change` and `El::on_focus_within_change`
      landed in #1985 (`fbae5a68a`) and are in our base; the tab strip still
      does not use them.
- [ ] **New upstream APIs to consider.** #2310 (`QuitResponse` and
      `App::on_quit_request` for macOS quit consent), #2339 (default Open Link
      and Copy Link menu), #2291 (`TabStrip::breaks`; evaluated against
      #2543's `TabGroup` in a ported branch and dropped — subtitles are
      vertical-only and the overflow fills the strip, reported in the
      issue's comments), #2317/#2335
      (content-sized overlays), #2319 (`ResizeSync`), #2330 (`GpuLossPolicy`),
      and, after the 2026-11-30 sync to `dev` at `6fc63df0`, the APIs listed in
      [`rune/README.md`](./rune/README.md) — `Tx::hold_frame`, vsync honoured
      everywhere, `work_area`, window size limits, `modal_wheel_outside`,
      `SplitPane`, rune-notify permission APIs, and the rest.
- [~] **3. Reflow.** `lu-zero/rio` branch `for-rune-term`: Rio main at
      `d2400983` plus our prompt (`d7f496b2b9`) and resize (`993a7cb3`)
      commits, the only rio-vt fixes still needed. Both are drafted upstream
      as #2132 and #2133, against #1707. A multi-line bash
      prompt survives a width change only with OSC 133 marks, from
      `rune-term shell-integration bash` or `zsh`. `preserve_scrollback` is
      still false on macOS in the plan.

This page is the status; the design doc is the original plan.
