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
