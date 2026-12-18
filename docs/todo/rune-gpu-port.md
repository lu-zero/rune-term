# Porting the grid pass to rune-gpu

Rune retired wgpu on 2026-12-15/16 (`004a181e4` migrated to its own
`rune-gpu`, `a91e271e9` removed the vendored wgpu tree, with no wgpu
fallback). Our renderer is a wgpu renderer: 279 `wgpu::` references in 11
files. This is the plan for moving it.

**Done** (2026-12-18, pin `c8f78177a0`): the pin moved, `[patch.crates-io]`
and the crates.io `wgpu` dependency went, term-grid and term-host took the
`rune` facade, and the 11 files alias `rune::wgpu as gpu`. No renderer logic
changed. Both lib suites, the seven headless graphics tests and the
`grid_pipeline` canary (sRGB and linear readback) pass on the new backend,
so the shader, vertex-format, binding and sRGB/blend risks below came out
clean. The phases are kept as the record of the plan.

## Why the first step is small

`rune::wgpu` still exists on dev as a facade: `pub use rune_gpu::*` plus the
WGSL-compiler registration. `rune-gpu` is wgpu-shaped (it was a wgpu wrapper
until the retirement), so most of our references keep their spelling. The
first PR swaps where the types come from, not how they are used:

- bump the Rune pin, delete `[patch.crates-io]` (the vendored packages are
  gone), drop the crates.io `wgpu` dependency from the workspace and the
  three manifests,
- add `use rune::wgpu as wgpu;` in the 11 files.

Do not add a direct `rune-gpu` git dependency: path and git sources are
different package identities, and a second copy would not unify with
`Frame::device`. `cargo tree -d` must show one `rune-gpu`.

## Mapping

| wgpu | rune-gpu |
|---|---|
| `Device`, `Queue` | same names, concrete backend exports |
| `Texture`/`TextureView`, `Sampler` | same names (`as_image_copy`, `create_view`, `size`) |
| `BindGroup`/`BindGroupLayout`, `RenderPipeline`, `ShaderModule` | same names |
| `TextureFormat`, `VertexFormat`, `BlendState`, `BufferUsages`, … | Rune-owned `rune_gpu::types` with the same variants |
| `RenderPass`, `CommandEncoder` | same methods, including `set_scissor_rect` |

An app reaches them through `Frame { device, queue, format, target, … }`
(`crates/rune/src/compose.rs`).

## Phases

0. **Spike (timeboxed, throwaway branch).** Pin bump, facade swap, then run
   only `grid_pipeline`. Answers the shader/vertex-format/blend/readback
   questions before any cleanup.
1. **Manifests and pin.** Workspace edits, lockfile, triage pin-bump
   fallout (Rune API and accesskit renames, rune-kit).
2. **term-grid** (247 refs, the bulk): `renderer.rs`, then `images.rs`, then
   `solid.rs`. Its unit tests are CPU-only, so `cargo check -p term-grid`
   can go green independently.
3. **term-host, then rune-term**: thread device/queue/format through
   `terminal.rs`, `render.rs`, `images.rs`; then `app.rs`, `grid_pass.rs`,
   `scrollback.rs`.
4. **Tests**: register the WGSL compiler in the headless helpers, run the
   image/snapshot/readback tests, add a pipeline-compile test inside a
   validation error scope.
5. **Cleanup**: rename the alias to `gpu`, update the design docs, status
   and comments that still say wgpu.

## Risks

- **rune-wgsl may reject our WGSL** (there is no naga): *checked*, and it does
  not. `grid.wgsl`, `image.wgsl` and `solid.wgsl` parse, validate and translate
  to MSL, HLSL 5.1 and SPIR-V 1.3 at origin/dev, and the MSL builds real Metal
  pipelines for the solid, image, grid-background and grid-text passes, with our
  exact seven vertex formats, bind groups and premultiplied blend. The only
  semantic caveat is that rune-wgsl emits no bounds checks for the runtime
  storage array, so the grid index must stay provably in range.
- **Vertex attribute pairing** (`Unorm8x4` with `vec4<f32>`, `Uint32x2`
  with `vec2<u32>`, `Sint32x2` with `vec2<i32>`): *checked*, every format we use
  maps in `metal/format.rs` and the shader-side types match.
- **Bind groups**: *checked* - uniform, read-only storage in the fragment
  stage, filterable textures and filtering samplers all work across two groups.
- **sRGB/blend parity**: still open. Expected bytes in tests came from
  wgpu-on-Metal, so the first readback test is the real check.
- **Silent validation errors**: still open. The facade drops uncaptured errors
  when no handler is set; put error scopes around pipeline creation in tests.
- **Wrong backend**: assert the headless adapter is Metal, or the noop
  backend would "pass" with no pixels.
- **WGSL compiler registration**: `Gpu::headless()` does not install it; a
  bare-GPU test must call `rune::gpu::register_wgsl_compiler()` itself.
- **One Rune revision**: term-grid must use the same `rune-gpu` as
  `Frame::device`, so the pin bump and the grid port are one change, and
  term-grid/term-host stop being Rune-free (they take the `rune` facade).

MSAA is not a risk: our pipelines and Rune's default are both `count: 1`.

## Tests

`grid_pipeline::premul_gray_survives_both_blends` is the canary (bg
pipeline, storage buffer, uniform, blend, sRGB and linear targets,
readback). `headless.rs` covers the app frame and the image buckets.
`RUST_MIN_STACK=33554432` is needed on this machine.

## Estimate

5.5-9 engineer-days, dominated by shader and pipeline bring-up
(spike 1-2, manifests 0.5-1, term-grid 1.5-2.5, host/app 1-1.5, tests 1-1.5,
cleanup 0.5).

## Recommended first PR

The "same spelling, new source" dependency swap, so pin-bump fallout and
GPU fallout stay separate. Do the Phase 0 spike on a throwaway branch first:
if `rune-wgsl` rejects a construct, the shape of the port changes.
