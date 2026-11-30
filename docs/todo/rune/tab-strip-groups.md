# Tab groups: why rune-term keeps its own strip

Checked against `anomalyco/rune` `dev` at `6fc63df0` (2026-11-30). Group
support is not needed by rune-term; we asked upstream whether group drag
and tear-out are planned in
[#2543](https://github.com/anomalyco/rune/issues/2543), which is still open
with no answering commit on `dev`.

`TabStrip` is a rune-kit widget, not part of Rune core. A tmux session is a
group of tabs in rune-term's strip — one per tmux window — and the strip in
`rune-term/src/chrome.rs` already draws and handles all of it with plain Rune
elements:

- a label ahead of the group's tabs, in a colour taken from the group's name,
- the group's tabs outlined and washed in that colour,
- `name | count` and only the selected tab once the label is pressed
  (collapsed),
- a grouped tab reorders only among its group's tabs, and
- dragging the label moves the label and its tabs as one block.

What rune-kit's `TabStrip` already offers — reorder springs, overflow
scrolling, tear-out, close, `TabItem::decorate` — is useful, but the group
behaviour above does not have to be upstreamed for rune-term to have it.

Since #2291, `TabStrip` also has `TabBreak`: a keyed element placed before a
tab, with a drag stopping at the break. Together with `TabItem::decorate`,
that is enough to compose group labels, group colour and intra-group
reorder on top of `TabStrip` in rune-term if the custom strip is ever
refactored. No new kit API is needed for those pieces.

What `TabStrip` still lacks even with `breaks` is dragging the break or
label to reorder whole groups, a group-level collapsed state, and group
tear-out. None blocks rune-term: the custom strip handles the first two,
and tear-out is not built at all — one `Model` owns the window's surfaces,
so a tab or group cannot be moved into another window.

The old design question — may a tab move from one group to another — stays
answered for rune-term: no, because a tmux window belongs to its session.
Browsers allow it. That difference is another reason to keep the policy in
the app's widget.

## Upstream reply

The reply to #2543 confirms the building blocks we already have:

- `rune::open_window` makes a window at runtime; `App::turn_scope` /
  `WindowSpec::turn_scope` can share a store across windows without locks,
  and `WindowSpec::state` can move state into a new window. For a live drag
  there is `TabStrip::on_tear_move`, `TabDragState::hand_off` and
  `set_incoming` / `incoming_slot`, with `WindowSpec::inactive()`.
- There is no decision yet on group support in `TabStrip`. `TabBreak` is
  static and `TabDragState` tracks one tab (`index`), so dragging a break
  would not coordinate with the strip's shifts, ghosts or incoming gap.
  The open design question is a dedicated `TabGroup` API with group reorder
  and tear-out handlers versus leaving groups to apps.

I added Firefox as prior art in the same issue: since Firefox 138 (2025),
groups are created by dragging a tab onto another, repositioned by dragging
the group, collapsed by clicking its label, and moved to a new window from
the label's context menu. Single-tab tear-out is older Firefox behaviour.
So this is a mainstream browser pattern, not a terminal-specific need.

Status: keep the custom strip. #2543 only asks whether upstream plans group
drag/tear-out building blocks; it does not ask for an implementation for
rune-term. This file records why the earlier proposal was dropped.
