# Selection lost after backgrounding or restoring

Sometimes the ability to select text is lost - a drag no longer selects -
after backgrounding an agent or restoring a session. It is not
reproduced deterministically yet; this note records what to check.

## Observed

- After a rerun, maki came back populated but with the wrong mouse mode:
  a drag did not select. Backgrounding it (Ctrl-Z) and running `fg`
  fixed it - and `fg` is exactly the program re-asserting its modes.

So the restored surface's mode set does not match what the program
believes it set. The replay is `restore_modes(ad.mode)` on adoption, from
the mode saved at handover; the program may also have changed modes during
the gap, whose output sits in the keeper's ring.

## First experiment

- Log `full_mode()` at handover and right after adoption, and the last
  mouse-mode bytes the program wrote, then compare.
- Try adoption without replaying the mouse bits and see whether the
  SIGWINCH `PtyLink::refresh` already sends makes the program re-assert
  them (it fixes the symptom by hand).

## Suspects

- **Mouse reporting left on.** While a program reports the mouse, a drag
  goes to the program, not the selection (Shift+drag bypasses it). A
  program that is suspended, backgrounded or restored around a mode
  change can leave `?1000`/`?1002`/`?1003` set. Check the pane's mode bits
  before and after the trigger, and whether Shift drag still selects.
- **Pointer state stuck in `Held`.** `term-host/src/surfaces.rs` keeps
  `Pointer { Idle, Held { button, selecting } }`; a restore that replaces
  the surface under a held drag could leave it held, so later moves
  extend nothing and the next press is swallowed.
- **Surface replaced under the selection.** A mux pane recreated on
  reattach gets a fresh surface and its saved input modes replayed
  (`restore_input_modes`); the old selection and pointer state belong to
  a surface that is gone.
- **Focus and route mismatch.** `tabs::focus_surface` and the per-window
  shown surface: a restored window may route pointer events to a surface
  whose selection is not the one shown.

## How to narrow it

1. When it happens, run `printf '\x1b[?1000$p'` (and 1002, 1003, 1006)
   in the pane to see which mouse mode is set.
2. Try Shift+drag: if that selects, the program has the mouse, not the
   app.
3. Check whether the trigger is the agent being suspended (Ctrl-Z),
   its tab backgrounded, the window losing focus, or a keeper adoption
   after a restart - they touch different state.

## Not yet done

No failing test, no deterministic repro. Start with the mode bits and
the pointer state, since both can be observed without guessing.
