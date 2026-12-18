# rune-term

A terminal emulator built on [Rune](https://github.com/anomalyco/rune),
which owns the window, tabs, splits and compositor. `term-vt` owns the terminal
host layer over [Rio](https://github.com/raphamorim/rio)'s VT and grid;
`term-grid` draws the cell grid on Rune's device.

## Features

- [Tabs](./docs/images/terminal-tabs.png) and [split panes](./docs/images/terminal-split.png), with whole-cell dividers and per-tab profiles.
- [Search](./docs/images/terminal-search.png), [selection](./docs/images/terminal-selection.png) and [scrollback](./docs/images/terminal-scrollback.png).
- Dropping files from Finder, Explorer or a file manager pastes their paths into the pane they landed on, as one shell-quoted word each.
- [OSC 8 and plain-URL links](./docs/images/terminal-link.png), with the address shown on hover and Cmd-click to open.
- [Multilingual text](./docs/images/terminal-multilingual.png) using the bundled font fallback tiers.
- Monochrome emoji out of the box: the bundled Noto Emoji fallback covers every emoji up to Unicode 15, and flags, ZWJ sequences and keycaps shape into one glyph. When the system has a color emoji face (Apple Color Emoji, Noto Color Emoji, Segoe UI Emoji), emoji are picked from there in color instead; without one the bundled face keeps prompts such as starship readable on hosts that ship no fonts at all.
- A settings window for profiles, themes and app behaviour: [theme editor](./docs/images/settings-themes.png), [General](./docs/images/settings-general-dark.png), [Profiles](./docs/images/settings-profiles-dark.png), [theme menu](./docs/images/settings-theme-menu-dark.png), [themes](./docs/images/settings-themes-dark.png) and [color editing](./docs/images/settings-color-dark.png).
- tmux and rmux sessions as tab groups, with splits inside a session; `rune-term-agent` keeps a session alive across a network change ([docs](./docs/agent.md)).

![A tmux session as a tab group with three panes: languages, colours and emoji](./docs/images/terminal-tmux-groups.png)

![A second tab in the same session, split into two panes](./docs/images/terminal-tmux-splits.png)

## Performance

Headless four-pane frames run at ~0.4 ms p50. A first render of 337 unique
kanji takes ~520 ms with fallback hinting, or ~280 ms with `hint_fallback =
false`; scrolling after that stays at ASCII speed.

## Crates

On crates.io: `term-font`, `term-atlas` and the six `term-font-data-*`
crates.
In this workspace: `term-vt` (host layer), `term-host` (generic terminal state),
`term-input` (keys), `term-grid` (cell-grid GPU pass), `rune-term-core` (Rune adapter),
plus the app and helpers. See [`docs/building.md`](./docs/building.md).

## Install

The app is not published yet. Build it from source:

```
git clone https://github.com/lu-zero/rune-term.git
cd rune-term
just install
```

This project provides a [justfile](https://github.com/casey/just) to automate installation:

| Command | What it does |
| --- | --- |
| `just install` | Builds and installs `rune-term`, `rune-term-keeper` and `rune-term-ctl` into `~/.local/bin`. |
| `just agent-install` | Installs `rune-term-agent` into `~/.local/bin` for roaming sessions. |
| `just bundle` | Builds a macOS `rune-term.app` with an identifier, so Rune can post system notifications. |
| `just install-shell-integration DIR` | Installs the bash and zsh prompt-mark files into `DIR`. |

Set `hint_fallback = false` under `[settings]` in `config.toml` to skip
autohinting fallback glyphs for a faster first render; leave it on unless the
installed faces already look right.

## Documents

- [Configuration](./docs/config.md) and [shell integration](./docs/shell-integration.md).
- [Control CLI reference](./docs/cli/) and [headless captures](./docs/shots.md).
- [Design and implementation status](./docs/todo/) and [contributing](./CONTRIBUTING.md).

## License

MIT. The bundled fonts are SIL OFL 1.1; code adapted from [Rune](https://github.com/anomalyco/rune) and [Rio](https://github.com/raphamorim/rio) is credited
in [`THIRD-PARTY-NOTICES.md`](./THIRD-PARTY-NOTICES.md).
