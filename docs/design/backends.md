# Backends

The IR runs on two backends: the GPU, for speed, and the CPU, as the reference.

## GPU (`isoline-gpu`)

- **Headless wgpu.** The adapter is requested with `compatible_surface: None`; no
  window is ever created. It works with Vulkan, Metal, DX12 and GL, and with
  software adapters (lavapipe, WARP) on CI machines. Which adapter it opens is
  explicit: [Choosing an adapter](#choosing-an-adapter).
- **One compute shader per stage.** Code generation emits a fixed **prelude** (hash and
  noise kernels, written once in WGSL) and `fn eval(u, v)`, which writes every
  output's channels into one `array<f32>` storage buffer, planar per output.
  Workgroups are 8×8. Large images are baked in row bands, so one binding stays under
  `max_storage_buffer_binding_size`.
- **Pipelines are cached** by a hash of the WGSL source. The GPU bakes
  `Compiled::gpu_program` ([params as uniforms](compiler.md#params-as-uniforms)), whose
  WGSL depends only on its structure: uniform slots are read from the uniform block
  (`P.u[i / 4][i % 4]`, four to a `vec4` as std140 requires) and written on every
  bake. A non-structural param or literal change therefore only rewrites the uniform
  buffer and dispatches again ([literals as uniforms](compiler.md#literals-as-uniforms)).
  `Gpu::needs_compile` says whether a bake would compile, and `Gpu::compile_staged`
  compiles a program's pipelines without baking, so a caller can compile on another
  thread (the editor's preview does). A test counts pipeline creations, and `isoline build` reuses a
  pipeline across targets of one graph that differ only in such params
  (`gpu_pipelines` in its JSON `build-finished` message).
- **Constants** are printed as `f`-suffixed literals in shortest round-trip form, so
  the GPU sees exactly the CPU's `f32` values. Non-finite constants, which WGSL cannot
  spell as literals, come in through the uniform block.
- **Errors** are captured with error scopes and reported as bake failures, never
  panics.
- **Cost.** Opening an adapter takes about 0.45 s and compiling a pipeline 0.03–0.9 s,
  growing with the op count, while the bake itself takes milliseconds. Nearly all of
  the compile is the driver's (naga parses and validates a 118 KB shader in under
  10 ms), and it grows faster than the code: repeated copies of a heavy expression
  cost far more than their op count suggests, which is why multi-tap builtins
  materialise a heavy input ([Passes](passes.md#multi-tap-builtins)). The driver
  caches compiled shaders on disk, so a program it has seen compiles fast again even
  in a new process; measure compile time with a program it has not seen. So for
  one-shot CLI bakes at 1024² or less the CPU is often faster end to end; the GPU wins
  at large sizes and in the editor, where the device and pipelines are reused.

### Choosing an adapter

`Gpu::shared` and `Gpu::new` choose the adapter themselves, rather than through
wgpu's `request_adapter`, so the choice is explicit and the same on every machine:

1. **Candidates.** Every adapter of the backends `WGPU_BACKEND` names (a
   comma-separated list: `vulkan`, `dx12`, `metal`, `gl`), or of all backends when it
   is unset. `WGPU_ADAPTER_NAME` keeps only adapters whose name contains it
   (case-insensitive); when none match, opening fails and lists the adapters found.
2. **Ranking.** Hardware before software, discrete first (wgpu's high-performance
   preference), then **Vulkan or Metal before DX12 before GL**. On Windows an NVIDIA
   or AMD GPU usually offers both Vulkan and DX12. Vulkan wins: it compiles our
   shaders faster and needs no shader compiler DLL.
3. **Fallback.** When the best adapter's device fails to open, the next one is tried,
   with a one-line `isoline-gpu: could not open …; trying the next adapter` on stderr.
   When no adapter is left, `--backend auto` bakes on the CPU with a note, and
   `--backend gpu` fails.

**DX12's shader compiler.** isoline never uses wgpu's default
(`Dx12Compiler::Auto`), which loads `dxcompiler.dll` from the DLL search path, so a
copy that any other program put on `PATH` gets used. That crashed every DX12 bake
(#144): an Electron app on `PATH` shipped Chromium's own "Dawn custom build" of DXC
1.8.2505, and it hits a deliberate trap (`ud2`, "Illegal instruction") compiling our
shaders. No error can be caught across that. isoline instead uses:

- `WGPU_DX12_COMPILER`, when set (`fxc`, `dxc`, `staticdxc`, `auto`). `dxc` loads
  `dxcompiler.dll` from the search path, so it is the user's choice to trust the copy found.
- otherwise a `dxcompiler.dll` **next to the isoline executable**, loaded by its
  full path (ship `dxil.dll` beside it).
- otherwise **FXC** (`d3dcompiler_47.dll`, part of Windows, found in `System32`
  before `PATH`). It is slower to compile than DXC, but DX12 is only chosen when
  there is no hardware Vulkan or when it is asked for.

**Reporting.** `GpuInfo` has the `backend`, the DX12 `shader_compiler` (`FXC`,
`DXC <path>`, plus `(WGPU_DX12_COMPILER=…)` when the variable chose it; `None` on
other backends) and `chosen_by` (`default`, or the `WGPU_BACKEND` /
`WGPU_ADAPTER_NAME` settings that narrowed the choice). `isoline build` prints them
on its `gpu` line and, with `--message-format json`, as a `{"type": "gpu", …}`
message; the editor's bake info shows the adapter and backend.

**Tests.** `tests/backends.rs` bakes a tiny graph on each of Vulkan, DX12, Metal and
GL in a child process (the test binary re-run with `WGPU_BACKEND` set), compares it
with the CPU, and skips a backend with no adapter here. A crash fails that backend's
check with its exit code instead of killing the test run.

### Timing and health

`Gpu::bake_timed` and `Gpu::bake_staged_timed` return a `BakeTiming`: pipeline lookup
(cache hits and misses, and the compile time of the misses), upload (uniforms,
weights, image textures), GPU work (submit to done, per submission) and readback. The
parts are disjoint wall-clock stretches, so they never add up to more than the total;
to measure per submission, each submission is waited for before the next is
recorded. `Gpu::info` names the adapter, the backend and whether it is a software
adapter; `Gpu::cached_pipelines` counts the cache. wgpu's device-lost callback and
uncaptured-error handler feed `Gpu::health` (ok; degraded, with the last uncaptured
error; or lost, with a reason). A bake on a lost device fails at once. A lost device
never recovers: callers drop the `Gpu` and make a new one, or call `Gpu::reset`, which
does that in place and keeps the `with_*` settings.

### One device per process

A process opens one wgpu `Instance` and `Device`: `Gpu::shared()` returns a handle on
it, opened by the first call, and every caller uses it: the editor's preview worker,
`:bake` and export, `isoline watch` and `isoline mcp` across their builds, and the GPU
tests. The pipeline cache belongs to the device, so it is shared too. A handle is
cheap to clone, and its `with_*` settings (memory budget, passes per submission) are
its own. `Gpu::new()` still opens a private device, for a caller that must not share
one (the test that simulates a device loss).

- **Threads.** Bakes from several threads run concurrently on the shared device.
  wgpu's device and queue are thread-safe and its error scopes are per thread, so each
  bake checks only its own errors.
- **Reset.** `Gpu::reset` on a shared handle (and `Gpu::reset_shared`) replaces the
  device for every handle in the process. A handle looks the device up on each call,
  so the next bake anywhere uses the new one. A bake already running keeps the old
  device until it ends, and fails cleanly if that device is lost.
- **Counting pipelines.** `Gpu::pipelines_created` and `Gpu::cached_pipelines` count
  the shared device's pipelines from every handle; a bake's own compiles are its
  `BakeTiming::cache_misses`, which `isoline build` reports and tests count.

Why one device: several devices in one process (one for the preview, another per
`:bake` or export, one per parallel GPU test) were what intermittent multi-second
stalls had in common.

## CPU (`isoline-cpu`)

- The reference backend. It evaluates the IR over **batches of 64 pixels**: each
  register is a `[f32; 64]` lane array, and each op is a tight loop. Rows are spread
  across threads with rayon; results do not depend on scheduling.
- All transcendental functions go through the `libm` crate, never the platform's
  libm, so output is identical on Linux, macOS and Windows, x86 and ARM.
- No FMA contraction (Rust never contracts implicitly).

## Keeping the backends in agreement

1. **One source of semantics.** Builtins lower to IR once. Only intrinsics (about
   five functions) and pass kernels are written twice. They use integer hashing and
   IEEE-exact operations (`+ - * floor`) wherever possible, with a fixed 8-direction
   gradient table instead of `sin` and `cos` of a hash.
2. **Cross-check tests.** Every example and every builtin's unit graph is baked on
   both backends and compared within `max |Δ| ≤ 1e-3` on normalised outputs (tighter
   on intrinsic-only tests). The GPU also bakes each example's uniform program with
   randomised non-structural params, and again with every float literal moved,
   against the CPU's canonical program.
3. **Golden images** come from the CPU backend only.

## Determinism

| Scope | Guarantee |
|---|---|
| CPU backend, any machine, OS and thread count | Bit-identical `f32` planes and encoded files. |
| GPU backend, one adapter and driver | Bit-identical (no atomics, no reductions, no races). |
| GPU against CPU, or across GPU vendors | Equal within tolerance, *not* bit-identical. |

So `--backend cpu` is the canonical mode for files that are committed or
content-hashed, and the GPU is for speed. Bit-identical results across vendors are a
non-goal: they would rule out the GPU's own arithmetic.

Rules that make this hold:

- No `fract(sin(x) * 43758.5)`-style hashes; a PCG-derived integer hash on `u32`
  (wrapping arithmetic is identical in Rust and WGSL).
- Lattice coordinates are converted with `floor`, then `i32`; periods are applied
  with an integer Euclidean modulo.
- Seeds are integers: `seed_eff = (graph_seed * 7919 + cli_seed * 104729 + node_seed)
  mod 2^24`, kept below 2²⁴ so it is exact as an `f32` operand, then mixed by the hash.
- Pixel centres are `uv = ((x + 0.5) / w, (y + 0.5) / h)`, computed identically.
- Quantisation is `q = floor(clamp(v, 0, 1) * (2^bits − 1) + 0.5)`, and sRGB encoding
  uses `libm::powf`.
- PNG and EXR writers are configured deterministically: fixed compression, no
  timestamps or variable metadata.

## Tiling

How tiling is implemented (what it means for users is in
[Tiling and outputs](../guides/tiling-and-outputs.md)):

- **Lattice noise**: the kernel evaluates at `uv * P` for an integer period `P` and
  wraps every lattice coordinate `i mod P` before hashing. Since `uv → uv + 1` maps to
  `q → q + P`, the hashed lattice is identical and the noise tiles exactly.
- **Simplex** uses a sheared triangular lattice (vertices at `(i − j/2, j)`) whose
  periods are `(1, 0)` and `(0, 2)`, so x-periods may be any integer and y-periods must
  be even. Lattice vertices are wrapped in unsheared space before hashing (the
  approach of Gustavson and McEwan's *psrdnoise*).
- **fBm**: octave *i* uses `freq · lacunarityⁱ`, rounded per octave.
- **Domain warping** stays periodic when the offset field is, because `q + offset(q)`
  shifts by the period when `q` does.
- **`wrap(s)`** is the minimum over the 3×3 neighbour copies `s.at(uv + k)`.
- **Finite differences** sample the function, which is periodic, so unlike image
  filters they need no explicit wrap addressing.
