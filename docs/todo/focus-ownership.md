# Focus ownership

Two overlays sometimes do not take keyboard focus: the in-pane search field
and the name prompt. Typing then goes to the shell.

## Fixed

- The name prompt's field is `El::autofocus`, which is what a modal focuses
  first.
- The search field mounts while it is *open*, no longer while it is focused:
  Rune's focus sync clears the model's `focused` flag when the field is not
  chosen, and that used to unmount the field and strand the pending request.
- The retry loop in `poll` is gone. It was unsound: it wrote into the same
  last-writer-wins focus slot that later handlers in the same poll overwrite,
  it read the previous frame's focus, and its ten-frame budget was arbitrary.

## The design that would settle it

One explicit focus owner per window, reconciled in one place:

- `Window` keeps an owner: the active pane, the search field, the name
  prompt, the tab search - plus the owner to return to.
- Handlers change the owner and the workspace; they do not call `tx.focus`
  for these targets. One reconciler emits at most one request per window,
  keeps it until the target exists, and stops when the real focus matches.
- Modals keep their own focus (Rune focuses the autofocus control, then
  returns it on close). The app should not race them with its own requests,
  and if several dialogs can be open, the model should order them rather
  than render several independent `Dialog::open(true)` layers.
- Overlay visibility is `open`, never "focused".
- A focused key is not an identity: every kit `TextInput` inner node is
  `input`, so checks must use the path (`Tx::focused_path`), and a test
  asserting `Some("input")` proves little.

## Races still open

- A handler later in the same poll can overwrite a focus request (a mux
  update, a notice, a close all call `focus_active`).
- Keys typed before the field is focused reach the shell.
- The prompt's return target can be stale if the tab or pane changed under
  it.
- Adopted startup has no explicit owner initialization.
