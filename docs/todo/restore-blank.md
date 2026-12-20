# A restored tab comes back blank

After a rerun, a tab that was a local tmux client with opencode inside
came back almost empty: the strip kept its title, and the pane showed one
opencode fragment ("+ 3 commands") and a cursor.

## What is ruled out

- The adoption replays the saved modes before the grid
  (`delegate::open_adopted`: an alternate-screen program's cells were
  captured on that screen, so the switch has to come first).
- `PtyLink::refresh` sets the winsize one column wider and back, so the
  adopted child gets a SIGWINCH and is expected to repaint.

## Open questions

- Is the tab rune-term's own mux attach, or a shell running `tmux`?
- Does resizing the window, pressing a key, or running `fg` bring the
  content back? If it does, the restore is fine and the program did not
  repaint; if it does not, the saved grid was already incomplete.
- Does it happen on every rerun or only sometimes?

Recorded from a screenshot; not reproduced headlessly yet.

## Update

The tab is a plain shell running tmux with opencode inside: the control
JSON reports `backend: "local"`, `session: null` for every tab, so it is
keeper adoption, not a mux reattach. On rerun it starts dark, so the
saved grid (or the replay of it) is wrong, not tmux.

A maki tab in the same session came back populated but with a wrong mouse
mode; Ctrl-Z + `fg` fixed that one. `fg` re-asserts the program's modes,
so for maki the mode replay on adoption does not match what the program
believes - see [`selection-lost.md`](./selection-lost.md).

Next: instrument `handover_all` (snapshot length, mode bits) and
`open_adopted` (injected bytes, mode after replay, grid after the first
refresh) so the next rerun says whether the snapshot or the replay is at
fault.

## The rerun race

A rerun can lose a tab outright: the app spawns a keeper per shell at exit,
each binds its socket only after reading the grid, and the next instance
scans the keepers directory and connects immediately. A keeper that had not
bound yet was invisible to the scan (or refused the connect), so its shell
was dropped and the keeper held it forever - a second rerun adopted it,
which is why another rerun "fixed" it.

Both halves are closed now: the hand-over waits (bounded) for each keeper's
socket to exist before the app exits, and adoption retries a connect while
the socket is missing or not yet accepting.

