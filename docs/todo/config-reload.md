# Live reload of configuration and themes

## Why

A config, profile, theme or host edit is read at startup, or when the
settings window writes it. An edit made elsewhere - a text editor, a `git
checkout`, another tool - needs a restart. Tern watches its plugin folders
and stylesheets and documents what a reload keeps; the same discipline
applies to our config directory.

## What to watch

`config.toml` (settings and hosts), `profiles/*.toml` and `themes/*.toml` in
the config directory. The settings window's own writes are filtered out by
content: a reload is only applied when the bytes differ from what we hold,
so saving from the editor cannot loop.

## What a reload does

- Re-read the directory. On a parse error keep the config we have (the
  app already refuses to overwrite an unreadable file; it should also
  refuse to replace a good one with a bad parse).
- Resolve the active profile and push the new config to the terminal, as
  the settings window does today: palette and face through the existing
  `metrics::apply_font` / `invalidate_theme` path, so a font change keeps
  the grid's cell count and resizes through `resize::apply`.
- Host changes only reshape the Session menu.
- Sessions, panes, keepers and scrollback are untouched: nothing restarts.
- The settings window re-drafts only when its page is not mid-edit, or
  keeps the draft and marks it stale.

## How

Start with a poll, no new dependency: a thread that fingerprints the
directory (paths, sizes, modification times) every 2 s, as Tern does where
a watch is not live. A `notify`-based watch (FSEvents, inotify,
ReadDirectoryChangesW) is a later upgrade if 2 s is too coarse - it is the
one place a dependency would earn its keep.

## Slices

1. The poll, the content filter, and applying palette/face/menu changes.
2. A debounce and the settings-window draft policy.
3. A `notify` watch, if wanted.
