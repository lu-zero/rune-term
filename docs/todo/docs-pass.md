# Public-item documentation sweep

Complete as of 2026-11-23. Every public item in the workspace now has a doc
comment, and the intra-doc links left by the earlier pass resolve.

`bf9942a` documented every public function and method and aligned the README
sections with `../winnow-args`. This change covers what that pass missed:
struct fields, enum variants, constants, types and modules, plus the four
broken or noisy links it left behind. No code, signature or behaviour changed.

The gate is:

```
RUSTDOCFLAGS='-D missing_docs' cargo doc --workspace --no-deps
```

It passes with no errors or warnings. No `missing_docs` crate attribute was
added; the flag stays on the command line. `just check-all` (formatting,
clippy on both feature sets, lib tests) also passes.
