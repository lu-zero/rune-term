# crates.io placeholders

These 0.0.1 crates reserve names for components that cannot be published yet:
their code depends on Rune or librio, or their short name is already taken on
crates.io. The real crates will be published as 0.1.0 or later; a published
version cannot be replaced, so these stay at 0.0.1.

| Reserved name | Why it waits |
| --- | --- |
| `rune-term`, `rune-term-core` | Depend on Rune and librio. |
| `rune-term-ctl`, `rune-term-keeper`, `rune-term-agent` | Depend on `rune-term-core`. |
| `font-picker` | Depends on Rune. |
| `term-cell-grid`, `term-color-picker`, `term-input-rs` | Reserve the names of `term-grid`, `color-picker` and `term-input`, whose short names are taken. |

See <https://github.com/lu-zero/rune-term> for the source.
