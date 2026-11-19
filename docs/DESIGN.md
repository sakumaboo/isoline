# isoline — Design Document

Status: draft v1 (MVP design). Owner decisions are marked **[decided]**; choices made
during design with a sensible default are marked **[default]** and listed again in
[Open questions](#18-open-questions).

> Naming: the project was renamed from its working name `sdforge` to **isoline**.
> Crates are `isoline-*`, the binary is `isoline`, graph files use the `.isoline`
> extension (`.iso` was rejected: it collides with disk images), and the project
> manifest is `isoline.toml`.

---

## 1. Summary

isoline is a procedural texture and signed-distance-field (SDF) generator for game
developers and graphics programmers. It borrows the *workflow* of node-based tools
like Substance Designer (graphs of generators and filters, named outputs, channel
packing, seeds and parameters) but its *source of truth is text*: a small, typed,
expression-oriented language that diffs cleanly in git. The node editor is a view of
that text, not the other way round.

A graph compiles through a typed IR into either WGSL (GPU preview and bake via
headless wgpu) or a CPU reference evaluator. The CLI bakes graphs headless and
deterministically, so textures can be regenerated from source in CI or as part of a
game build.

```text
// examples/cells.isoline
param scale: int = 6 in 1..32

let cells  = worley(uv, freq=scale, jitter=0.9)
let height = cells |> smoothstep(0.0, 0.6) |> invert
let warped = fbm(uv, freq=4, octaves=5).at(uv + curl(uv, freq=3) * 0.02)

out height = height * mix(0.8, 1.0, warped)
out normal = normal_from_height(height, strength=2.0)
out albedo = gradient_map(height, [0.0: #1a1c2c, 0.5: #5d275d, 1.0: #ffcd75])
```

```console
$ isoline build examples/cells.isoline --size 1024
  compiled  cells.isoline   3 outputs · 212 ops  (4.1 ms)
     baked  cells           gpu · 1024×1024       (18 ms)
     wrote  out/cells_height.png  out/cells_normal.png  out/cells_albedo.png
```

## 2. Goals and non-goals

### Goals

1. **Graphs are code.** A readable text format with a formatter, good diagnostics,
   and stable diffs. Every editor action maps to a textual edit.
2. **Math-first.** SDFs are a first-class type; masks, normals, curvature and AO are
   derived analytically or by finite differences of the *function*, not by blurring
   images.
3. **Headless and deterministic.** `isoline build` runs with no window, no surface and
   optionally no GPU. Same graph + same seed + same backend ⇒ bit-identical output.
4. **Tiling done properly.** Periodic lattice noise, wrap-aware SDF evaluation, and
   tile-aware filtering, so tileability is a property of the graph, not a post-process.
5. **Game-pipeline friendly.** Project manifest, many outputs per graph, channel
   packing, CLI suitable for build systems (exit codes, machine-readable output,
   incremental rebuilds), and later engine importers.
6. **Fast iteration.** Live preview in an editor that feels like a terminal tool.

### Non-goals

- Painting, photo-sourced materials, or image-based workflows (no "import a photo and
  blur it"). Image *inputs* may come later but are not a design driver.
- A general-purpose shader language. The language is deliberately small: no loops,
  no recursion, no mutable state. Repetition is expressed with builtins (`fbm`,
  `octaves=`) that the compiler unrolls.
- Mesh generation, 3D modelling, or rendering a material preview with lighting
  beyond a simple lit-normal preview.
- Bit-identical output *across* backends or GPU vendors (see §9).

## 3. Prior art and positioning

| Tool | Strengths | What isoline does differently |
|---|---|---|
| **Substance Designer** | Industry standard; huge node library; mature output/packing workflow. | Proprietary binary-ish `.sbs` XML that does not diff or merge well; GUI-first; headless batch tools exist but are licensed. isoline is text-first, open source, headless by design. |
| **Material Maker** | Open source (Godot); node graph compiled to GLSL; good node set. | GUI-first, JSON graphs, tied to the Godot runtime. isoline borrows the "compile the graph to one shader" idea but adds a typed IR, a CPU reference backend and a text language. |
| **Texture Lab** | Lightweight GPU node-based texture generator. | Same space, GUI-first. isoline targets programmers and pipelines. |
| **FastNoise2** | Very fast SIMD noise library with a node-tree "encoded" format. | A library, not a texture tool; no SDFs, outputs, or packing. isoline's CPU backend uses the same idea of evaluating a node tree in batches. |
| **libnoise** | Classic module-graph noise library. | Same composition model (modules = nodes) but runtime-dispatched per module; isoline compiles the graph instead of interpreting each node. |
| **Shadertoy / hand-written shaders** | Unlimited expressiveness. | No outputs, packing, tiling guarantees, determinism or pipeline story. isoline is "Shadertoy with a type system and a build system". |

Positioning: *the procedural texture tool you can put in a git repo and a CI job.*

## 4. Architecture overview

```text
 .isoline text ──► lexer ──► parser ──► AST ──► check (types, names) ──► lower
                                         ▲                                  │
                       editor views ─────┘                                  ▼
                                                    scalar SSA IR (isoline-core)
                                                      · hash-consing (CSE)
                                                      · constant folding
                                                      · dead-code elimination
                                                         │              │
                                               WGSL codegen        CPU batch evaluator
                                               (isoline-gpu)       (isoline-cpu)
                                                         │              │
                                                         └──► f32 planes ◄┘
                                                                  │
                                                         isoline-io (PNG/EXR, packing)
```

Key idea: **nodes are not runtime objects.** Each builtin is a *lowering rule* that
emits IR. Only a handful of primitive *intrinsics* (integer hash and the lattice
noise kernels) need a hand-written implementation per backend. `fbm`, `ridged`,
`curl`, SDF booleans, `normal_from_height`, `gradient_map` and so on are expressed in
IR, so they are automatically identical in structure on both backends.

## 5. The graph language

### 5.1 Lexical structure

- UTF-8 source. Whitespace and newlines are insignificant; statements start with a
  keyword, so no separators are needed and pipelines may continue on the next line.
- Comments: `// to end of line`. (`#` is reserved for colour literals.)
- Identifiers: `[A-Za-z_][A-Za-z0-9_]*`.
- Numbers: `12`, `0.5`, `.5`, `1e-3`. A literal without `.`/exponent is an `int`.
- Colour literals: `#rgb`, `#rrggbb`, `#rrggbbaa`, written in sRGB and converted to
  linear at compile time.
- Keywords: `param let out set in`.
- Operators: `+ - * / %  |>  .  ,  :  =  ..  ( ) [ ]`.

### 5.2 Statements

```text
param NAME [: TYPE] = EXPR [in LO..HI]    // tweakable constant, overridable from CLI/manifest
let   NAME [: TYPE] = EXPR                // named sub-expression (a field over uv)
out   NAME [: TYPE] = EXPR                // an output texture
set   NAME = EXPR                         // graph setting: tile, seed
```

Order of statements matters only for name resolution: a name must be defined before
use (this keeps files readable top-to-bottom and prevents cycles by construction).
Redefinition is an error.

Settings:

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `tile` | bool-ish int (0/1) or `true/false` | `true` | Periodic noise / wrap-aware ops. |
| `seed` | int | `0` | Graph seed; combined with each node's `seed=` and the CLI `--seed`. |

### 5.3 Expressions

```text
expr     := pipe
pipe     := additive ( "|>" IDENT [ "(" args ")" ] )*
additive := term (("+" | "-") term)*
term     := unary (("*" | "/" | "%") unary)*
unary    := "-" unary | postfix
postfix  := primary ( "." IDENT [ "(" args ")" ] )*
primary  := NUMBER | COLOR | IDENT | IDENT "(" args ")" | "(" expr ")" | stops
args     := [ arg ("," arg)* [","] ]
arg      := [ IDENT "=" ] expr
stops    := "[" expr ":" expr ("," expr ":" expr)* [","] "]"
```

Sugar, all resolved in the parser so the checker sees only calls:

- **Pipe**: `a |> f(b, k=c)` ≡ `f(a, b, k=c)`; `a |> f` ≡ `f(a)`.
- **Method call (UFCS)**: `a.f(b)` ≡ `f(a, b)`. So `h.at(q)` ≡ `at(h, q)`.
- **Swizzle**: `.x .xy .rgb .yx …` (1–4 components from `xyzw` or `rgba`, no parens).
- **Stops**: `[t0: v0, t1: v1, …]` is a gradient literal (positions and values may be
  any expressions; it is a compile-time list, not a runtime array).

### 5.4 The implicit domain: `uv` and `.at()`

Every expression is a **field**: a function of the domain coordinate `uv`
(`vec2`, `[0,1)²`, origin top-left, `v` pointing down — image convention).
`at(f, q)` re-evaluates the field `f` with `uv := q`. This one primitive gives us:

- domain warping: `fbm(uv, freq=4).at(uv + 0.05 * curl(uv, freq=2))`
- finite differences: `normal_from_height(h)` samples `h.at(uv ± ε)`
- wrap-aware SDFs: `wrap(s)` takes `min` over `s.at(uv + k)`, `k ∈ {-1,0,1}²`

The compiler implements `at` by substitution while lowering (re-lowering the
sub-expression with a different coordinate binding). Hash-consing deduplicates work
that is evaluated at the same coordinate twice.

Other implicit values: `texel` (`vec2`, `1/size`), `pi`, `tau`.

### 5.5 Example

```text
// examples/bricks.isoline — tileable bricks with chipped edges
param rows: int = 8
param cols: int = 4
param gap = 0.03 in 0.0..0.1

set seed = 7

let b      = bricks(uv, rows=rows, cols=cols, offset=0.5)       // sdf, per-brick local
let chip   = fbm(uv, freq=16, octaves=4) * 0.04
let shape  = (b + chip) |> round(0.01)
let mask   = shape |> fill(soft=0.004)
let height = mask * (0.85 + 0.15 * perlin(uv, freq=24))

out height = height
out normal = normal_from_height(height, strength=3.0)
out albedo = gradient_map(height, [0.0: #2b1d14, 0.6: #8a4b2f, 1.0: #c47a52])
out orm    = pack(r=1.0 - 0.3 * (1.0 - mask), g=mix(0.9, 0.6, mask), b=0.0)
```

### 5.6 Formatting

`isoline fmt` (M2 stretch / M3) produces canonical text: one statement per line,
aligned `=` within a block of consecutive statements, `|>` chains broken one per line
when the line exceeds 90 columns, named args with no spaces around `=`. The editor
applies the formatter on save. The formatter must be idempotent and preserve
comments; this is a hard requirement because graph files are reviewed in PRs.

As built (M5): literals are copied from the source rather than re-printed, so
formatting can never change a value; a statement with a comment *inside* it is kept
verbatim; trailing comments align within a block (gofmt style); runs of blank lines
collapse to one. Tests check idempotence and that every example compiles to the
identical IR before and after formatting.

## 6. Type system

### 6.1 Types

| Type | Components | Notes |
|---|---|---|
| `float` | 1 | |
| `int` | 1 | **Compile-time only** (octaves, counts, seeds, periods). Every `int` expression must constant-fold; coerces to `float`. |
| `vec2`, `vec3`, `vec4` | 2/3/4 | Component-wise arithmetic. |
| `color` | 4 | Linear RGBA. Nominally distinct from `vec4` so outputs know to sRGB-encode. |
| `sdf` | 1 | Signed distance in uv units (negative inside). |
| `stops` | – | Compile-time gradient list; only valid as a builtin argument. |
| enum idents | – | e.g. `basis=simplex`, `mode=multiply`; only valid as builtin arguments. |
| `field3d` | – | **v2.** 3D volumes (§16). |

### 6.2 Coercions (implicit, one step)

- `int → float`
- `float → vecN / color` (splat) — only where a generic `T` is being unified
- `sdf → float` (a distance *is* a number; the reverse requires `as_sdf(x)`)
- `vec4 ↔ color` unify to `color` (colour wins, so outputs stay colour-tagged)

Arithmetic: `T op T` and `T op float` / `float op T` for `T ∈ {float, vecN, color}`.
`sdf + float` and `sdf - float` stay `sdf` (offsetting a distance field is still a
distance field); `sdf * float` stays `sdf` (uniform scaling). `sdf + sdf` is an error
with a hint to use `union`, `smooth_union` or `min`. Anything producing an `sdf` is
promised to be a (bound on a) distance; the checker cannot prove Lipschitz bounds, so
this is a convention, documented per builtin.

### 6.3 Builtin signatures

Builtins are declared in a table (name, category, doc string, parameters with types
and defaults, return type, lowering function). The table drives: type checking, named
argument binding, error messages ("did you mean `octaves`?"), `isoline nodes`,
editor autocompletion, and generated docs. Parameter types:

- concrete type (`float`, `vec2`, …)
- generic `T` — numeric; all `T` params unify; a `float` splats into a vector `T`
- `const int` — must constant-fold
- `field` — passed *unevaluated* so the builtin can sample it at other coordinates
- enum — one of a fixed set of identifiers

## 7. IR and compiler pipeline

### 7.1 Passes

1. **Lex/parse** → AST with byte spans on every node. The parser recovers at statement
   keywords so one typo yields one error, not twenty.
2. **Resolve & check** → every expression gets a type; names resolve to params, lets
   or builtins; argument lists are bound against signatures. All diagnostics carry a
   primary span plus optional labelled secondary spans and notes.
3. **Lower** → scalar SSA IR. Vectors are *scalarised* (a `vec3` is three registers).
   Lets are lowered lazily and memoised per `(let, coordinate)` pair. `at()` lowers its
   field with a new coordinate pair.
4. **Optimise** — performed by the IR builder as it goes:
   - hash-consing: identical `(op, operands)` return the existing register (CSE);
   - constant folding using the *same* scalar functions as the CPU backend;
   - algebraic identities that are exact in IEEE f32 (`x*1`, `x+0` with care for
     `-0.0`, `x*0` is **not** folded because of NaN/inf);
   then a final **DCE** pass keeps only registers reachable from outputs and
   renumbers them densely.

### 7.2 IR shape

```rust
enum Op {
    Const(f32),
    CoordU, CoordV,               // the current pixel's uv
    Un(UnOp, Reg),                // neg abs floor ceil fract sqrt sin cos tan exp log sign round trunc
    Bin(BinOp, Reg, Reg),         // add sub mul div min max pow atan2 mod step
    Tern(TernOp, Reg, Reg, Reg),  // clamp mix smoothstep select(c>0 ? a : b)
    Intr(Intrinsic, [Reg; N]),    // hash, value, perlin, simplex, worley
}
struct Program { ops: Vec<Op>, outputs: Vec<Output { name, ty, regs }>, meta }
```

The IR is a flat list in topological order (SSA; a register is the index of the op
that defines it). It has no control flow. Every op returns exactly one `f32`.

Semantics are defined explicitly where WGSL builtins are loose: `clamp` is
`min(max(x, lo), hi)`, `smoothstep` is the polynomial written out (WGSL's is
undefined for `e0 ≥ e1`), `mod(x, y) = x - y*floor(x/y)`, `fract(x) = x - floor(x)`.

### 7.3 Why scalar SSA

- The CPU backend becomes a ~40-case batch interpreter over `f32` lanes — no vector
  types, trivially auto-vectorised by LLVM.
- WGSL codegen is a straight print of `let rN: f32 = …;`; drivers re-vectorise.
- Hash-consing on scalars finds more sharing than on vectors (e.g. `p.x` reuse).

## 8. Backends

### 8.1 GPU (isoline-gpu)

- **Headless wgpu**: request an adapter with `compatible_surface: None`; no window is
  ever created. Works with Vulkan/Metal/DX12, and with software adapters
  (lavapipe/WARP) on CI machines.
- Codegen emits one compute shader: a fixed **prelude** (hash + noise kernels, written
  once in WGSL) + `fn eval(u, v)` that writes every output's channels into one
  `array<f32>` storage buffer, planar per output.
- Workgroup 8×8. Large images are baked in row bands so a single binding stays under
  `max_storage_buffer_binding_size`.
- Shaders are cached by a hash of the WGSL source.
- Constants are emitted as `f`-suffixed literals printed in shortest round-trip form,
  so the GPU sees exactly the CPU's `f32` values. Non-finite constants (which WGSL
  cannot spell as literals) are passed in through the uniform block.
- Validation errors are captured with error scopes and reported as bake failures,
  never as panics.
- Measured (M3, RTX 4060 / Vulkan, release build): opening the adapter takes ~0.45 s and
  compiling the pipeline 0.03–0.9 s per graph (it grows with op count), while the bake
  itself takes milliseconds. For one-shot CLI bakes at ≤1024² the CPU backend is often
  faster end to end; the GPU wins for large sizes and for the editor, where the device
  and pipelines are reused. A persistent pipeline cache (`wgpu::PipelineCache` on disk)
  and moving params to uniforms (open question 7) are the planned mitigations.
- Parameters are compile-time constants **[default]**: a param change recompiles. WGSL
  compilation is milliseconds for MVP-sized graphs. Moving non-structural params into
  a uniform buffer is an M6 optimisation.

### 8.2 CPU (isoline-cpu)

- The reference backend. Evaluates the IR over **batches of 64 pixels**: each register
  is a `[f32; 64]` lane array, each op is a tight loop. Rows are distributed across
  threads with rayon; results do not depend on scheduling.
- All transcendental functions go through the `libm` crate, never the platform libm,
  so output is identical on Linux/macOS/Windows/x86/ARM.
- No FMA contraction (Rust never contracts implicitly).

### 8.3 Keeping the backends in agreement

1. **Single source of semantics.** Builtins lower to IR once. Only intrinsics (≈5
   functions) are written twice; they use integer hashing and IEEE-exact operations
   (`+ - * floor`) wherever possible, with a fixed 8-direction gradient table instead
   of `sin/cos` of a hash.
2. **Cross-check tests.** Every example graph and every builtin's unit graph is baked
   on both backends and compared with a tolerance (`max |Δ| ≤ 1e-3` on normalised
   outputs; tighter on intrinsic-only tests). These tests run whenever an adapter is
   available (including software adapters) and are skipped with a notice otherwise.
3. **Golden images** are produced by the CPU backend only.

## 9. Determinism

| Scope | Guarantee |
|---|---|
| CPU backend, any machine/OS/thread count | **Bit-identical** f32 planes and encoded files. |
| GPU backend, same adapter + driver | Bit-identical (no atomics, no reductions, no races). |
| GPU vs CPU, or across GPU vendors | Equal within tolerance (§8.3), *not* bit-identical. |

Consequences: `isoline build --backend cpu` is the canonical mode for CI artefacts that
are committed or content-hashed; `--backend gpu` is for speed. The default is `auto`
(GPU if available, else CPU) for interactive use; the manifest can pin `backend = "cpu"`.

Rules that make this hold:
- No `fract(sin(x)*43758.5)`-style hashes; a PCG-derived integer hash on `u32`
  (wrapping arithmetic is identical in Rust and WGSL).
- Lattice coordinates are converted with `floor` then `i32`; periods applied with an
  integer Euclidean modulo.
- Seeds are integers: `seed_eff = (graph_seed * 7919 + cli_seed * 104729 + node_seed) mod 2^24`
  (kept below 2^24 so it is exact as an `f32` IR operand), then mixed by the hash.
- Pixel centres are `uv = ((x + 0.5) / w, (y + 0.5) / h)` computed identically.
- Quantisation: `q = floor(clamp(v, 0, 1) * (2^bits − 1) + 0.5)`; sRGB encoding via
  `libm::powf`.
- PNG/EXR writers are configured deterministically (fixed compression level, no
  timestamps or variable metadata).

## 10. Tiling

`set tile = true` (the default) makes every output periodic over `uv ∈ [0,1)²`.

- **Lattice noise** (value, perlin, worley): noises take the domain coordinate and a
  `freq`. With tiling on, `freq` must be a compile-time constant and is rounded to an
  integer `P` (warning if it changed); the kernel evaluates at `uv * P` and every
  lattice coordinate is wrapped `i mod P` before hashing. Since `uv → uv + 1` maps to
  `q → q + P`, the hashed lattice is identical and the noise tiles exactly.
- **Simplex**: uses a sheared triangular lattice (vertices at `(i − j/2, j)`) whose
  periods are `(1, 0)` and `(0, 2)`, so x-periods may be any integer and y-periods
  must be even. In tile mode `freq` is rounded to an even integer (with a warning)
  and lattice vertices are wrapped in unsheared space before hashing (the approach of
  Gustavson & McEwan's *psrdnoise*).
- **fBm and friends**: octave *i* uses `freq · lacunarityⁱ`, rounded per octave in
  tile mode. Integer lacunarity (the default, 2) keeps the intended spectrum.
- **Domain warping** stays tileable as long as the warp offset field is itself
  periodic (it is, if it is built from tileable nodes), because `q + offset(q)` shifts
  by the period when `q` does.
- **SDFs**: `repeat(p, n)` (domain repetition with integer `n`) is periodic by
  construction. Shapes that cross the tile border use `wrap(s)`: the minimum over the
  3×3 neighbour copies `s.at(uv + k)`. `bricks`/`cells` do their own neighbour-cell
  checks so per-cell shapes may overhang cells.
- **Finite differences** (`normal_from_height`, `curvature`, `ao_from_height`) sample
  the *function* at `uv ± ε`, which is periodic, so there are no seams — unlike image
  filters that need explicit wrap addressing.
- **Mips** (v2, with KTX2/DDS): generated with wrap addressing on tileable outputs.

With `set tile = false`, `freq` may be any (even non-constant) value and no wrapping
happens.

The editor's preview has a 2×2 / 3×3 "tile view" so seams are visible immediately, and
`isoline check --seams` (M3) measures the border discontinuity numerically.

## 11. Node catalogue

The full, generated reference is [`docs/nodes.md`](nodes.md) (`isoline nodes --markdown`;
a test keeps it in sync with the catalogue).

All noises return values in **[0, 1]** (approximately for gradient noises)
**[default]** — texture-friendly; `n * 2 - 1` gives the signed form.

### 11.1 MVP

| Category | Builtins |
|---|---|
| Domain | `uv`, `texel`, `at(f, q)`, `repeat(p, n)`, `cell_id(p, n)`, `rotate(p, angle)` |
| Noise | `value`, `perlin`, `simplex`, `worley`, `worley_f2`, `worley_edge`, `rand`, `curl`, `fbm`, `ridged`, `billow`, `warp(f, by)` |
| Patterns | `checker(p, n)`, `bricks(p, rows, cols, offset)`, `gradient_linear(p, angle)`, `gradient_radial(p, center)` |
| SDF primitives | `circle(p, r)`, `box(p, size)`, `segment(p, a, b)`, `ngon(p, r, n)` |
| SDF operators | `union`, `intersect`, `subtract`, `smooth_union`, `smooth_intersect`, `smooth_subtract`, `round`, `onion`, `wrap`, `as_sdf` |
| SDF → mask | `fill(s, soft)`, `outline(s, width, soft)` |
| Adjust | `remap`, `invert`, `posterize`, `levels`, `blend(a, b, mode, opacity)`, `gradient_map`, `grayscale`, `saturate` |
| Derived | `normal_from_height`, `curvature`, `ao_from_height` |
| Output | `pack(r, g, b, a)`, `rgb`, `rgba` |
| Math | `abs floor ceil fract sqrt sin cos tan exp log sign round min max clamp mix smoothstep step pow atan2 mod length distance dot normalize` |

### 11.2 Later

- 3D: `perlin3`, `worley3`, `simplex3`, tileable 3D noise (all axes wrapped), `field3d`
  slices and volume outputs (v2).
- Shape library: `ellipse`, `arc`, `bezier`, `star`, `heart`, text glyph SDFs.
- Scatter: `scatter(shape, density, jitter, rotation)` with neighbour-cell checks.
- Flood fill / cell-id lookups, `distance_transform` of masks (needs multi-pass).
- Image inputs (`image("x.png")`) and texture-to-SDF.
- Erosion (iterative, multi-pass — needs a pass graph, see open questions).
- User functions: `fn ring(p: vec2, r: float) -> sdf = abs(circle(p, r)) - 0.01`.

## 12. Outputs, formats and channel packing

Outputs are declared in the graph (`out NAME = expr`); how they are written is
decided by the manifest/CLI, so the *math* and the *packaging* diff separately.

Default encoding by type:

| Output type | Channels | PNG default | EXR |
|---|---|---|---|
| `float` | 1 (gray) | 16-bit linear | f32 |
| `sdf` | 1 (gray) | 16-bit, stored as `0.5 + d` **[default]** | f32, raw `d` |
| `vec2` | 2 → written as RG(B=0) | 8-bit linear | f32 |
| `vec3` | 3 | 8-bit linear | f32 |
| `vec4` | 4 | 8-bit linear | f32 |
| `color` | 4 (RGB if alpha ≡ 1) | 8-bit **sRGB** | f32 linear |

`pack(r=, g=, b=, a=)` is the first-class channel-packing node: each argument is a
`float` field; missing channels default to `0` (`a` defaults to `1`). Because packing
is just an expression, ORM/MRAO/whatever layout is a one-liner and the components can
also be emitted individually; CSE ensures shared work is computed once.

MVP formats: **PNG** (8/16-bit, gray/RGB/RGBA) and **OpenEXR** (f16/f32, gray/RGB/RGBA).
v2: **KTX2** and **DDS** with BC1/3/4/5/7 and ASTC (via an encoder crate such as
`intel_tex_2`/`basis-universal` bindings, behind a feature flag), mip chains.

File naming: `{out_dir}/{graph}_{output}.{ext}` by default, overridable per output.

Because distances are in uv units, `0.5 + d` maps every distance that fits inside the
texture into [0, 1], so an `sdf` output survives a 16-bit PNG with ~1.5e-5 uv precision
and the shape's edge sits at mid-grey. Use EXR for raw signed values. Files whose bytes
are unchanged are not rewritten, so build systems see no spurious modifications.

## 13. CLI

```text
isoline build [PATHS...]       bake graphs (files, dirs, or the manifest's targets)
        --size N | --size WxH
        --out DIR              (default: ./out or manifest out_dir)
        --backend auto|cpu|gpu
        --format png|exr       --bits 8|16|32
        --only OUTPUT[,..]     bake a subset of outputs
        --param NAME=VALUE     override a param (repeatable)
        --seed N               global seed mixed into every node
        --message-format human|json
        --manifest FILE        use this manifest instead of searching for isoline.toml
        --force                bake even if the outputs are up to date
isoline fmt [PATHS...]         rewrite graphs in canonical form (§5.6)
        --check                don't write; exit 1 if a file would change
isoline check [PATHS...]       parse + type-check, print diagnostics (no bake)
        --seams                also measure border discontinuity per output (exit 1 on a seam)
isoline watch [PATHS...]       rebuild on change (debounced), keep going on errors
isoline ir FILE [--emit ir|wgsl]   dump the optimised IR or generated WGSL
isoline nodes [NAME]           list builtins / show a signature and docs
isoline init                   write an isoline.toml and an example graph
isoline fmt PATHS... [--check] format graph files (M3)
isoline edit [FILE]            launch the editor (execs the isoline-editor binary)
```

Exit codes: `0` success, `1` diagnostics (errors), `2` usage error, `3` I/O or GPU
failure. `--message-format json` prints one JSON object per diagnostic/artefact for
build-system integration.

Output style: aligned verb column (`compiled`, `baked`, `wrote`, `warning`, `error`)
coloured with a single accent, a progress bar only when stderr is a TTY, `NO_COLOR`
respected. Diagnostics render with source snippets and labelled spans:

```text
error[E0203]: unknown argument `octave` for `fbm`
   ╭─[examples/cells.isoline:4:32]
   │
 4 │ let warped = fbm(uv, freq=4, octave=5)
   │                              ───┬──
   │                                 ╰── did you mean `octaves`?
───╯
```

### 13.1 Project manifest (`isoline.toml`)

```toml
[project]
name    = "my-game-materials"
out_dir = "assets/textures/generated"

[defaults]
size    = 1024
backend = "cpu"        # canonical for committed artefacts
format  = "png"

[[target]]
graph = "materials/bricks.isoline"
size  = 2048
params = { rows = 10, gap = 0.02 }

  [target.outputs.height]
  format = "exr"
  bits   = 16

  [target.outputs.albedo]
  file   = "bricks_BaseColor.png"
```

`isoline build` with no paths builds every target in the nearest manifest (searching
upwards from the current directory). Paths given explicitly are baked with defaults
merged from the manifest, if any. Incremental builds (M5) skip targets whose
build key matches a stamp file and whose output files all exist; `--force` bakes
anyway. As built, the key is FNV-1a 64 over the isoline version, the *optimised IR*
(which already reflects the source, params, seed and size, so edits that do not change
the program, such as reformatting or comments, do not trigger a rebake), the
requested backend, and each output's path, format and bit depth. Stamps live in
`<out_dir>/.isoline/<graph>.stamp`; a failed write removes the stamp.

### 13.2 Watch mode

`isoline watch` watches graph files and the manifest, debounces 100 ms, rebuilds only
the affected targets, prints a one-line result per rebuild, and never exits on graph
errors.

## 14. Editor

### 14.1 Look and feel **[decided]**

Terminal/TUI aesthetic built in egui: monospace everywhere, dark palette with one
accent (amber `#ffb000` **[default]**), box-drawing panel borders with the title
inset in the top border, square corners, no shadows or gradients, dense rows,
keyboard-first, status line at the bottom, `:`-style command line / command palette.

Palette: background `#0c0c0c`, panel `#121212`, border `#3a3a3a`, text `#c8c8c8`,
dim `#6c6c6c`, accent `#ffb000`, error `#ff5f5f`, warning `#d7af5f`, ok `#87af87`.

### 14.2 Layout

```text
┌─ bricks.isoline ───────────────────────┐┌─ preview: albedo ── 512² ─ tile 2×2 ┐
│  1 param rows: int = 8                 ││                                      │
│  2 param cols: int = 4                 ││   ░░▒▒▓▓██▓▓▒▒░░  ░░▒▒▓▓██▓▓▒▒░░    │
│  3 param gap = 0.03 in 0.0..0.1        ││   ▒▒▓▓██▓▓▒▒░░▒▒  ▒▒▓▓██▓▓▒▒░░▒▒    │
│  4                                     ││   ▓▓██▓▓▒▒░░▒▒▓▓  ▓▓██▓▓▒▒░░▒▒▓▓    │
│  5 let b = bricks(uv, rows=rows, …)    ││                                      │
│  6 let chip = fbm(uv, freq=16) * 0.04  ││   [1]height [2]normal [3]albedo [4]orm│
│ ▌7 let shape = (b + chip) |> round(…)  │└──────────────────────────────────────┘
│  …                                     │┌─ params ─────────────────────────────┐
└────────────────────────────────────────┘│ rows   8      ━━━━━━━●───────── int  │
┌─ graph ────────────────────────────────┐│ cols   4      ━━━●───────────── int  │
│  [uv]──┬─►[bricks b]──►[shape]──►[mask]││▸gap    0.030  ━━━━━━━━━●─────── f32  │
│        └─►[fbm chip]───┘          │    │└──────────────────────────────────────┘
│                        [height]◄──┘    │┌─ diagnostics ────────────────────────┐
│                          ├─►(out normal)││ ok · 4 outputs · 212 ops            │
│                          └─►(out albedo)││                                      │
└────────────────────────────────────────┘└──────────────────────────────────────┘
 NORMAL │ bricks.isoline [+] │ ✓ 0 err 0 warn │ gpu 3.1ms │ 512² │ ln 7, col 12 │ :help
```

### 14.3 Interaction model

- **Text is the source of truth.** The code pane is a full editor with syntax colours
  and inline diagnostics. Every edit re-parses (debounced ~120 ms) and re-bakes the
  preview on a worker thread; the last good preview stays up while there are errors.
- **Bidirectional editing.** The graph pane is derived from the AST. Edits in the
  graph/params panes are applied as *text edits* to precise spans (e.g. dragging a
  param slider rewrites the default literal in `param gap = 0.03`), so they show up
  in git exactly like hand edits. MVP: params and selection are bidirectional; wiring
  edits from the graph pane (connect/disconnect → text rewrite) are M5.
- **Modes (vim-ish).** `INSERT` while the text pane has focus; `Esc` → `NORMAL`.
  In NORMAL: `i` edit text, `:` command line, `Ctrl+P` command palette,
  `1`–`9` select output, `t` cycle tile view (1×1/2×2/3×3), `c` cycle channel
  (rgb/r/g/b/a), `j`/`k` select param, `h`/`l` decrement/increment
  (`H`/`L` ×10), `gg`/`G` first/last param, `Space` force re-bake, `?` help.
- **Commands:** `:w`, `:e FILE`, `:q`, `:bake [size]` (full-res bake to disk via the
  same code path as the CLI), `:size N`, `:backend cpu|gpu`, `:fmt`, `:help`.

As built (M4): `isoline-editor` is its own binary (eframe/egui 0.37, wgpu renderer).
The CLI is also a library (`isoline_cli::cmd::build`) and `:bake` calls it in-process
with a capturing terminal, so editor bakes and `isoline build` cannot diverge. Also:
`Enter` enters INSERT, arrow keys mirror `j`/`k`/`h`/`l` in NORMAL, `Ctrl+S` saves,
`F5` bakes, `:wq`/`:q!`/`:e!`, `:tile N`. Params without a declared range get a
slider range fixed when first seen. While the file has a parse error the preview,
output tabs and params keep their last good state (read-only). The graph pane
selects (click a node → cursor jumps to its statement; cursor → node highlighted).
`:fmt` and save both run `isoline fmt` (save skips it while the buffer has parse
errors).

Wiring edits (M5) are text rewrites too. **Connect**: drag a node onto another; the
target's *source input* (found by following first operands: a call's first argument,
so the start of a `|>` chain, or a binary operator's left side) is replaced by the
dragged name. **Bypass**: right-click a node → "bypass X" replaces every reference to
`X` in it with X's own source input (or a param's literal). Anything that no longer
type-checks is reported as usual. `u` / `Ctrl+Z` in NORMAL undo param, wiring and
fmt edits; typing has its own undo in INSERT.

## 15. Workspace layout

```text
isoline/
├─ Cargo.toml                 workspace
├─ crates/
│  ├─ isoline-core/           types, scalar IR, builder (CSE + folding), DCE, scalar semantics,
│  │                          reference noise intrinsics (shared by the folder and the CPU backend)
│  ├─ isoline-lang/           lexer, parser, AST, diagnostics, builtin catalogue, checker, lowering
│  ├─ isoline-cpu/            batch IR evaluator, rayon baking
│  ├─ isoline-gpu/            headless wgpu context, WGSL codegen + prelude, banded bake
│  ├─ isoline-io/             PNG/EXR writers, encodings, packing, manifest model
│  ├─ isoline-cli/            `isoline` binary: build/check/watch/ir/nodes/init
│  └─ isoline-editor/         `isoline-editor` binary: egui TUI-styled editor
├─ examples/                  sample graphs (also used by tests)
├─ tests/golden/              golden PNGs (CPU backend), regenerated with ISOLINE_BLESS=1
├─ docs/DESIGN.md
└─ .github/workflows/ci.yml   fmt, clippy -D warnings, test (GPU tests skip w/o adapter)
```

Dependency direction: `core ← lang ← {cpu, gpu} ← io ← {cli, editor}` (io depends on
core only; cli/editor depend on everything). Nothing below `cli`/`editor` depends on
a windowing crate, so the headless path never links winit.

## 16. Testing

- **Unit tests**: lexer/parser (including error recovery and span accuracy),
  checker diagnostics (snapshot of rendered messages), IR folding/CSE/DCE.
- **Intrinsic tests**: periodicity (`f(u) == f(u + 1)` exactly, in tile mode) for
  every lattice noise; value-range checks; hash avalanche sanity.
- **Golden images**: each `examples/*.isoline` is baked at 128² by the CPU backend and
  compared byte-for-byte with `tests/golden/*.png`. `ISOLINE_BLESS=1 cargo test`
  regenerates them; diffs are visible in PR review because they are images.
- **CPU/GPU cross-check**: same graphs on the GPU, tolerance compare (§8.3).
- **Seam tests**: for every example, the left/right and top/bottom border columns are
  compared against the opposite border's neighbour to assert tileability.
- **CLI tests**: run the binary on fixtures, assert exit codes and files written.
- **Determinism test**: bake twice with different rayon thread counts; compare hashes.

## 17. Roadmap

| Milestone | Content |
|---|---|
| **M0** Design | This document, licences, contributing guide. |
| **M1** ✓ Language | Workspace, CI, lexer, parser, diagnostics, checker, IR + optimiser, `isoline check`, `isoline ir`. |
| **M2** ✓ CPU bake | Noise intrinsics, CPU evaluator, PNG/EXR, `isoline build`, examples, golden + seam tests. |
| **M3** ✓ GPU bake | WGSL codegen, headless wgpu, banded bakes, cross-check tests, `--backend`, `isoline nodes`, manifest, watch. |
| **M4** ✓ Editor | TUI-styled egui editor: text pane, live preview, params, graph view, status line, command palette. |
| **M5** ✓ Polish (MVP release 0.1) | `fmt`, incremental builds, JSON messages, graph-pane wiring edits, docs site generated from the catalogue. |
| **v2** | 3D volumes and tileable 3D noise, KTX2/DDS/BCn/ASTC, mips, scatter, user functions, multi-pass ops (blur, distance transform, erosion). |
| **v3** | Engine integrations: Unity ScriptedImporter and Godot import plugin reading `.isoline` directly (via the CLI or a C ABI), Unreal via CLI commandlet. |

## 18. Open questions

Decisions the owner should confirm; the default in **bold** is what is implemented.

1. **File extension**: **`.isoline`** vs `.isl` (clashes with Inno Setup) vs `.iso`
   (clashes with disk images).
2. **Noise range**: **[0,1]** (texture-friendly) vs signed [-1,1] (math-friendly)?
3. **Tiling default**: **on** for every graph, or opt-in?
4. **Seeds**: per-node seeds are **explicit** (`seed=` defaults to 0, so two identical
   `perlin(uv)` calls are identical). Alternative: derive default seeds from the `let`
   name, which is stable under edits elsewhere but surprising when renaming.
5. **Coordinate convention**: **origin top-left, v down** (image/DirectX/most engines)
   vs math convention y-up.
6. **Normal map convention**: **OpenGL (Y+)** by default with `flip_y=true` for DirectX?
7. **Params as compile-time constants** (recompile on change) vs uniforms. Simpler and
   folds better; may need revisiting for very large graphs in the editor.
8. **Accent colour** for the editor/CLI: **amber `#ffb000`**, or green `#5fd75f`?
9. **Multi-pass operators** (blur, distance transform, erosion) break the "one
   function of uv" model. Proposal for v2: an explicit `pass` construct that bakes a
   field to an intermediate texture at a declared resolution and exposes it as a
   sampled field.
10. **Editor as subcommand vs separate binary**: MVP ships **`isoline-editor`
    separately** so the CLI never links windowing code; `isoline edit` could exec it.
11. **Licensing of example assets/golden images**: same dual licence as code (**yes**)?
12. **Argument order of `smoothstep`/`step`**: **value first** (`smoothstep(x, e0, e1)`,
    `step(x, edge)`) so they read naturally in pipes (`h |> smoothstep(0.2, 0.8)`), unlike
    GLSL's `smoothstep(e0, e1, x)`. Alternative: GLSL order, at the cost of the pipe example.
13. **`round` overloading**: `round(s: sdf, r)` is the SDF corner-rounding operator and
    `round(x)` is the math function; the overload is picked by the type of the first
    argument. Alternative: rename the SDF operator (`rounded`, `inflate`).
14. **SDF primitives are centred at the origin of `p`** (**math convention**:
    `circle(uv - 0.5, 0.3)`, `repeat(uv, 4)` returns cell-local coordinates centred on 0).
    Alternative: centre at (0.5, 0.5) with an explicit `center=` argument.
15. **`normal_from_height` scale**: slopes are measured in uv units and multiplied by
    `0.01 * strength` (**resolution-independent**). Alternative: per-pixel differences,
    which match some DCC tools but make normals flatter at higher resolutions.
16. **`rand(p)`** hashes the integer cell `floor(p)` (**cell noise**: `rand(cell_id(uv, n))`,
    or `rand(uv / texel)` for per-pixel white noise). Alternative: hash the float bits.
17. **SDF outputs in PNG** are stored as **`0.5 + d`** (uv units). Alternative: a
    configurable spread (`0.5 - d / spread`, as in font SDF atlases), or clamping raw `d`.
18. **Editor preview backend**: **CPU by default**. Because params are compile-time
    constants (question 7), every slider move recompiles the GPU pipeline (~0.1–0.3 s),
    while a 512² CPU preview takes tens of milliseconds. `:backend gpu` switches.
    Revisit once params become uniforms.
19. **MSRV 1.95**, raised from 1.85 because eframe/egui 0.37 (the editor) require it.
    Alternative: pin an older egui to keep a lower MSRV for the CLI crates only.
20. **`:bake` refuses unsaved buffers** ("`:w` first") because it runs the exact CLI
    path, which reads the file. Alternative: save automatically before baking.
21. **Graph wiring semantics**: connect replaces the target's *source input* (first
    operand chain) and bypass splices a node's input into its users (see §14.3).
    Alternative: per-argument ports on nodes (drop onto a specific argument), which
    needs a richer node layout; deferred until users ask for it.
