# Passes

How multi-pass operators work inside. What they mean for users is in the
[Passes guide](../guides/passes.md), and the syntax in
[the language reference](../reference/language.md#passes).

## Why passes

Every value is a field, a pure function of `uv` that the compiler inlines into one
shader. `at()` and the `field` builtins read a field at a few *other* coordinates by
evaluating it again there, which is cheap when the number of taps is small and fixed.
Some operators do not fit: a blur reads hundreds of taps per pixel (and a blur of a
blur costs taps²), a distance transform needs a global search, and erosion is
iterative. These need a field's *values* stored on a grid and read back.

A pass is a deliberate exception to "math first": use one when an operator is
non-local by nature, not to blur away aliasing that an analytic form would avoid.
Iteration stays inside builtins (`steps=`), so the language still has no loops.

## Model

A **pass** is a *materialised* field: its expression is evaluated once at the pixel
centres of its own grid (`W×H`, addressing `wrap` or `clamp`), stored as `f32`, and
read back by **sampling**. A compiled graph is a **stage DAG**: each pass is a stage
that finishes before any stage that samples it, and the outputs are the final stage.
A graph without passes has exactly one stage, whose program is exactly the
single-stage `Program`, so its IR, `isoline ir` text, golden images and build stamps do
not change.

There are three ways to create a pass: a `pass` item; a multi-pass builtin, which
materialises its `field` input, runs its kernels on that grid, and leaves a pass that
the call site samples; and a multi-tap builtin with a heavy input
([below](#multi-tap-builtins)), which materialises the input it would otherwise
evaluate once per tap.

- **Coordinates.** A pass's expression is evaluated with `uv` bound to its own pixel
  centres. `at()` therefore changes where a pass is *sampled*, never what is inside
  it. Field arguments already follow this rule, so passes add no new rule for `at()`.
- **Identity.** Passes are hash-consed like ops: two passes with the same input IR,
  kernel, arguments, resolution and addressing are one pass. That is how
  `erode_hydraulic` and `erosion_flow` share one simulation.
- **Grids.** Texel `(i, j)` of a `W×H` pass is at `uv = ((i + 0.5)/W, (j + 0.5)/H)`,
  computed exactly as output pixels are.
- **Sampling** is bilinear on the four nearest texel centres, with weights computed in
  `f32` by explicit arithmetic on both backends. `wrap` maps texel indices with an
  integer Euclidean modulo, so a wrapped pass is exactly periodic; `clamp` clamps
  them. Why not the GPU's hardware sampler: its interpolation weights are
  low-precision fixed point on common hardware and would break the cross-check.
- **Aligned reads.** When the reader's coordinate is the unmodified `uv` and its grid
  equals the pass's (an `auto` pass read by the outputs), the compiler emits a direct
  texel `Load`. Without it, `(x + 0.5)/W · W − 0.5` is not always exactly `x` in
  `f32`, and reading a pass would blur it slightly.
- **Derivatives.** A bilinear field has piecewise-constant slopes, so the
  finite-difference builtins clamp their step to at least one texel of every pass the
  field reads. This and the materialised inputs of multi-tap builtins are the only
  places where passes change how an existing builtin lowers.
- **Params.** Structural operator arguments (`steps`, `kind`, `res`, `addr`, `seed`)
  shape the stage DAG; the rest are uniforms. A kernel whose loop length depends on a
  uniform (the blur's tap count) reads it from the uniform, so dragging a blur radius
  dispatches again without compiling.
- **Seeds.** An operator that needs randomness hashes `seed_eff` with the step number
  and the texel's integer coordinates. There is no RNG state, so results do not depend
  on scheduling.

## Staged IR

```rust
struct Staged { passes: Vec<Pass>, main: Program }  // passes in topological order
struct Pass { res: Res, addr: Addr, channels: u8, kind: PassKind }
enum PassKind {
    Eval(Program),            // pointwise, over the pass's grid
    Image(..),                // a decoded image input
    Blur { .. }, EdtColumns { .. }, EdtRows { .. },
    Thermal { .. }, Hydraulic { .. },
}
Op::Sample { pass, chan, u, v }  // bilinear, with the pass's addressing
Op::Load   { pass, chan }        // aligned read
```

- One `Builder` builds every stage: `eval_pass` registers (and hash-conses) a pass,
  `read` emits a `Load` when the read is aligned and a `Sample` otherwise, and
  `finish_staged` runs DCE per stage and over the DAG, so `--only` and thumbnails
  compute only the passes they reach. `Load` reads the texel containing the
  coordinate (`floor(u·W)`, addressed), which at a pixel centre of the same grid is
  exactly that pixel.
- Every stage's program carries the same uniform slots, so all stages share one
  uniform block.
- A `let` is lowered once per stage grid and `texel`, so a `let` that uses `texel`
  means each stage's own.
- `Compiled::staged` and `gpu_staged` hold the DAG; `program` and `gpu_program` stay
  its `main`.
- `isoline ir` prints each pass as a header (`pass 3 · erode_thermal.1.outflow · 512²
  wrap · thermal outflow talus=0.6 rate=0.5 scale=0.1 ← pass 2`) followed by its
  program, and `--emit wgsl` prints one shader per stage.

A multi-pass call lowers its field argument as an `Eval` pass named `NAME.in` on the
operator's grid, then the kernel passes (`NAME.x` and `NAME` for a blur, `NAME.columns`
and `NAME` for a distance transform), where `NAME` is the builtin's name, or the
`pass` item's when the call is the item's whole value (then the result *is* the pass,
with no copy). An input that is already an aligned read of a pass on the same grid
reuses it. A constant input folds: a blur to the constant, a distance transform to
`±√2`, erosion to the height itself and flow and deposition to 0. Kernel arguments
are constants or uniform slots.

## Multi-tap builtins

`normal_from_height` (4 taps), `curvature` (5) and `ao_from_height` (17) read their
input at small offsets of the current coordinate. Inlined, each tap is another copy
of the whole input in the shader, and a GPU driver's compile time grows faster than
the code. In issue #137, a height of about 30 noise evaluations, read by both AO and
the normal, made one 118 KB shader with 22 copies. Its compile took 19 s in the
NVIDIA Vulkan driver, and naga's share was under 10 ms.

So `Lowerer::taps` **materialises a heavy input**: it lowers the input once, as an
`Eval` pass on the current stage's grid, with the graph's addressing (`wrap` when it
tiles). The pass is named after the input's `let`, or `NAME.in`, and each tap samples
it. The zero-offset tap of `curvature` and AO is an aligned `Load`. Hash-consing
shares one pass between the builtins that read the same input. Through `Res::Auto`
the pass follows the bake size, a thumbnail's size, or the `res` of the `pass` item
being lowered. It also takes part in the pass cache and in `--only` DCE like any
other pass. With the input materialised, the #137 graph is two shaders of 12 KB and
24 KB, compiling in 0.6 s in all.

- **When.** The input is materialised when `Lowerer::tap_cost(input) × taps` is over
  `TAP_BUDGET` (2048). The estimate counts 1 per arithmetic op and component, 24 per
  noise evaluation (three for Worley, one per fractal octave), 8 per other call and 2
  per pass read, with every re-evaluation counted (`at`, `warp`, `scatter`, `wrap`,
  inlined taps). Two points calibrate it. The `marble` example's height costs about
  350, so its normal, about 1 400 inlined and compiling in 0.8 s, stays inline. The
  #137 height costs about 800, so even its normal alone (3 200) is materialised:
  4.3 s to compile inlined, 0.3 s as a pass. No example crosses the budget, so no
  golden changes.
- **Why the typed tree.** The estimate reads the checked tree, not the IR, so the
  CPU's folded program and the GPU's uniform program choose alike, whatever the
  params' values. A param that folds `x * 1` in one program and not in the other must
  not move a graph across the budget.
- **Only at `uv`.** Under `at`, `warp`, `scatter` or `wrap`, the taps can be anywhere,
  even outside `[0, 1]`, where a pass clamps or wraps instead of evaluating the
  function. There the input stays inline, and if it is over the budget, warning
  **W0010** suggests a `pass` item, which samples the same way by the user's choice.
- **Not `wrap` and `scatter`.** They evaluate their input outside `[0, 1]` by design:
  `wrap` at the neighbouring tiles, `scatter` at local coordinates around each copy.
  A pass cannot stand in, so they always inline.
- **Results.** The normal's taps are one texel apart, at texel centres of the pass,
  so they read the stored values almost exactly; the #137 normal map is unchanged
  in 8 bits. AO's taps fall between texels and are bilinear, so AO moves by up to
  about `1e-2` on high-frequency heights (mean `1e-3` in #137). With
  `set tile = false`, the edge pixels' outer taps clamp to the edge instead of
  extending the function. The CPU and GPU sample alike, so the cross-check holds at
  `1e-3`.
- **Why not a WGSL function per tap.** We tried emitting the input as one WGSL
  function called per tap: the #137 shader was 30 KB instead of 118 KB, but took
  20.8 s to compile instead of 19.3 s, because the driver inlines the calls. Only
  sharing the *values* helps.

## Kernels

Kernels are hand-written on both backends, like the noise intrinsics: the IR has no
control flow and cannot express them. The shared per-texel arithmetic and
host-computed constants live in `isoline_core::kernel` and `isoline_core::erosion`;
the CPU runs those functions, and the WGSL kernels repeat them.

- **Blur.** `r_px = radius · n` along each axis. Taps run from `−m` to `m` in that
  order: `gaussian` weights are `exp(−k²/2σ²)` with `σ = r_px/3`, `box` weights are 1,
  for `|k| ≤ floor(r_px)`, plus one tap at `floor(r_px) + 1` scaled by the fraction of
  `r_px`, so the result changes continuously with the radius. Weights are normalised
  in `f64` on the host and uploaded, so both backends use identical weights. Over 512
  texels is E0312; the kernels also clamp, for a uniform radius changed without
  recompiling.
- **Distance transform**, exact and separable:
  1. *Columns* (one invocation per column on the GPU): each texel gets the distance in
     texels to the nearest texel of the *other* class in its column, negative inside,
     `±1e9` when the column has none. One linear sweep writes each run from its two
     ends; with `wrap` the line starts at a class boundary and is periodic.
  2. *Rows* (one invocation per texel): the nearest texel of the other class,
     `min over x′ of (Δx/W)² + (a(x′)/H)²`, searched outwards from `x` until `(k/W)²`
     can no longer beat the best candidate.

  The result is `±(√best − 0.5/max(W, H))`, shifted by half a texel so the zero level
  lies on the texel edges between the classes. Distances are Euclidean in uv, so
  non-square grids are exact. Both backends run this same algorithm, gather-only and
  with an exact minimum, so they differ only by `f32` rounding. The row stage costs
  `O(d)` per texel for a distance of `d` texels. Why not jump flooding: it is
  approximate and would be a different algorithm from the CPU's.
- **Thermal erosion**, two passes per step. *Outflow*: each of the 8 neighbours whose
  drop exceeds the talus has an excess `e_i = h − h_i − t_i`, with
  `t_i = talus · dist_i / scale`; the texel sends `rate/2 · max e_i` in all, split in
  proportion to the `e_i`. *Apply*: `h − k · Σ e + Σ_n k_n · e_n→self`. Material is
  conserved up to rounding.
- **Hydraulic erosion** (after Mei, Decaudin and Hu 2007), three passes per step, with
  state `(terrain, water, sediment, accumulated flow)` and flux `(L, R, T, B)` in two
  `rgba32float` textures. *Flux*: rain `d + rain · (0.5 + j)` with `j` a hash of the
  texel, step and seed, then per pipe `f = max(0, 0.9 · f_old + 0.5 · Δsurface)`,
  scaled so no more than the water leaves (0.9 damps sloshing). *Erode*: the new
  depth, the velocity from the mean flux (clamped to one texel per step), a capacity
  `capacity · max(sin α, 0.05) · |v| · min(d, 0.01)`, then dissolve or deposit.
  *Advect*: sediment is read back along `v`, and water evaporates. `erosion_flow` reads
  `a / (steps · rain)`, and `erosion_deposit` the height minus the input. Why not
  droplet erosion: droplets scatter writes, which needs atomics on the GPU and a
  serial loop on the CPU, breaking both determinism guarantees.

Every erosion step is passes of the stage DAG, not a loop inside one pass, so the GPU
records them into its normal submissions (with their watchdog and cancel points),
the memory budget counts them, and the CPU frees each step's textures after the next.

## Running stages

**CPU.** Stages run in order with a barrier between them. Inside a stage, rows
(columns, for the column passes) are split across rayon. `Eval` stages use the batch
evaluator, which gains `Sample` and `Load`. A pass is a whole `f32` plane per channel,
with no banding, because it is read at random positions. Each pass is freed after its
last reader, so peak memory is the largest live set.

**GPU.** Each pass is one or more compute dispatches into a texture on its own grid;
then the main stage is baked in bands as before. A graph without passes goes through
`Gpu::bake` unchanged.

- Intermediates are `r32float` or `rgba32float` storage textures (`vec2` and `vec3`
  padded to four channels). Both allow storage writes and unfiltered loads in core
  WebGPU, so no optional feature is needed. Why textures and not storage buffers: a 2D
  texture has no `max_storage_buffer_binding_size` cap; its limit is
  `max_texture_dimension_2d`, requested at the adapter's maximum.
- Every stage binds the passes it reads as `texture_2d<f32>` and reads them with
  manual bilinear filtering from `textureLoad`. The helpers in `sample.wgsl` mirror
  `isoline_core::sample`, including a saturating float-to-int conversion written out
  and neighbour indices computed so they cannot overflow.
- Kernels are fixed WGSL (`kernels.wgsl` with `kernel_blur.wgsl`, `kernel_edt.wgsl`,
  `kernel_erosion.wgsl`, `kernel_thermal.wgsl`, `kernel_hydraulic.wgsl`), with a
  small uniform block of their own at binding 0, the output at 1, inputs from 2, and
  the blur's weights as a storage buffer.
- Pipelines are cached by WGSL hash and entry point; bind group and pipeline layouts
  by target and texture count. A param change on a pass graph creates no pipeline.
- **Submissions.** Passes are recorded into GPU submissions of at most 16
  (`budget::PASSES_PER_SUBMISSION`), to stay under the OS GPU watchdog (2 s on
  Windows) and to give the editor a point to cancel at. The output is the same bit for
  bit as one submission (tested on a 40-pass chain). A texture is dropped once the
  submission of its last reader is submitted.
- **Limits and memory.** Before anything is allocated, `budget::check` checks that no
  stage samples more passes than the adapter binds (at least 16) or writes more than
  4, and that no grid exceeds `max_texture_dimension_2d`; then it estimates the peak
  memory per submission. wgpu does not report an adapter's memory, so the budget is
  4 GiB on a discrete GPU and 2 GiB otherwise (`ISOLINE_GPU_MEMORY_MIB`,
  `Gpu::with_memory_budget`). Over a limit, the bake fails naming the pass, or the
  submission at the peak and its three largest passes.
- **Why not split oversized stages.** Splitting a wide stage exactly needs extra
  passes on the reader's grid holding the sampled values; splitting an oversized grid
  needs tiled textures and a tile lookup in every read. Both cost memory and passes
  for graphs that real examples don't reach, and the CPU bakes such graphs anyway.

**Differences between backends.** The arithmetic is the same `f32` sequence, but WGSL
division is not correctly rounded and GPU compilers may fuse multiply-adds, so weights
can differ by a few ulps. Pass graphs agree within `1e-4` to `1e-3`. Iterative kernels
amplify differences, so erosion is cross-checked on 8-step unit graphs at
`max |Δ| ≤ 1e-3` and on full examples at a mean of `1e-3` and a maximum of `1e-2`.

## Caching

- **Within one build.** The build key hashes the whole staged program. Targets of one
  `isoline build` run that produce an identical pass reuse it from memory. There is
  no on-disk pass cache.
- **In the editor.** `isoline_core::stages::pass_keys` gives each pass a key from its
  IR, the values of the uniform slots it reads, its resolved grid, addressing,
  channels, its image's hash and the keys of the passes it reads; `plan` picks the
  passes a bake must run when some are already at hand. Both runners take
  `StageHooks` (`isoline_cpu::bake_staged_with`, `Gpu::bake_staged_with`): `cached`
  offers kept textures, `computed` hands back new ones, and `proceed` is called before
  each pass (each GPU submission) and before the output stage, and may stop the bake.
  The preview worker keeps one LRU cache per backend, capped at 512 MiB each
  (`passcache::CAP`). Nothing is invalidated explicitly: an edit that matters changes
  the key, and stale entries age out. Thumbnails are lowered at thumbnail size, so
  their `auto` passes are recomputed there while fixed-grid passes come from the
  preview's bake.

## Alternatives considered

- **Taps through `at()` only.** Works for small fixed stencils, but blur cost
  multiplies with nesting and the distance transform and erosion cannot be written.
- **Implicit passes only.** Less syntax, but the grid cannot be chosen, the cost is
  invisible on the canvas, and an expensive field sampled many times cannot be cached.
- **A `bake(f, res=…)` builtin** instead of the `pass` item. No new keywords, but a
  pass is a stage boundary with a real cost, and a top-level item makes that visible
  in the text and on the canvas, names it for `isoline ir` and the status line, and
  keeps `res` out of argument lists.
- **Settings as attributes** (`#[res(512)] let x = …`). Attributes never change the
  IR; resolution does.
- **Round-tripping through files.** Manual, and breaks "one graph, one build".
