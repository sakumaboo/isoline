# Design

These pages describe how isoline is built and why, for contributors. What the
language means is specified in the [reference](../reference/language.md); these pages
cover how it is implemented.

- This page: goals, architecture, key decisions, the crates, testing and the
  roadmap.
- [The compiler](compiler.md): parsing, checking, lowering, the IR, params as
  uniforms.
- [Backends](backends.md): the GPU and CPU backends, determinism and tiling.
- [Passes](passes.md): the staged IR behind multi-pass operators.
- [The editor](editor.md): the editor, the shared edit crate, the language server,
  the live session and MCP.

## Summary

isoline is a procedural texture and signed distance field generator for game
developers and graphics programmers. It borrows the workflow of node-based tools such
as Substance Designer (graphs of generators and filters, named outputs, channel
packing, seeds and params), but its source of truth is text: a small, typed,
expression-oriented language that diffs cleanly in git. The node editor is a view of
that text, not the other way round.

A graph compiles through a typed IR into WGSL (for GPU bakes through headless wgpu)
or into a CPU reference evaluator. The CLI bakes graphs headless and
deterministically, so textures can be regenerated from source in CI or as part of a
game build.

## Goals

1. **Graphs are code.** A readable text format with a formatter, good diagnostics and
   stable diffs. Every editor action maps to a text edit.
2. **Math first.** SDFs are a type of their own. Masks, normals, curvature and AO are
   derived analytically or by finite differences of the *function*, not by blurring
   images.
3. **Headless and deterministic.** `isoline build` runs with no window, no surface
   and optionally no GPU. The same graph, seed and backend give bit-identical output.
4. **Tiling done properly.** Periodic lattice noise, wrap-aware SDF evaluation and
   tile-aware filtering, so tileability is a property of the graph, not a
   post-process.
5. **Friendly to game pipelines.** A project manifest, many outputs per graph,
   channel packing, a CLI for build systems (exit codes, machine-readable output,
   incremental rebuilds), and later, engine importers.
6. **Fast iteration.** A live preview, in an editor that feels like a terminal tool.

## Non-goals

- Painting, photo-sourced materials or image-based workflows. Image *inputs* exist,
  but they are not what the design is driven by.
- A general-purpose shader language. The language is deliberately small: no loops,
  no recursion, no mutable state. Repetition is expressed with builtins (`fbm`,
  `octaves=`, `steps=`) that the compiler unrolls or runs as passes.
- Mesh generation, 3D modelling, or a material preview beyond a simple lit normal.
- Bit-identical output *across* backends or GPU vendors (see
  [Determinism](backends.md#determinism)).

## Prior art

| Tool | Strengths | What isoline does differently |
|---|---|---|
| Substance Designer | The industry standard; a huge node library; a mature output and packing workflow. | Its `.sbs` XML does not diff or merge well, it is GUI first, and its batch tools are licensed. isoline is text first, open source and headless by design. |
| Material Maker | Open source (Godot); compiles a node graph to GLSL. | GUI first, JSON graphs, tied to the Godot runtime. isoline borrows "compile the graph to one shader" and adds a typed IR, a CPU reference backend and a text language. |
| Texture Lab | A lightweight GPU node-based texture generator. | GUI first. isoline targets programmers and pipelines. |
| FastNoise2 | A very fast SIMD noise library with a node tree format. | A library, not a texture tool: no SDFs, outputs or packing. isoline's CPU backend uses the same idea of evaluating a node tree in batches. |
| libnoise | A classic module-graph noise library. | The same composition model, dispatched per module at run time; isoline compiles the graph instead. |
| Shadertoy | Unlimited expressiveness. | No outputs, packing, tiling guarantees, determinism or pipeline story. isoline is "Shadertoy with a type system and a build system". |

In one line: the procedural texture tool you can put in a git repository and a CI
job.

## Architecture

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

The key idea: **nodes are not runtime objects.** Each builtin is a *lowering rule*
that emits IR. Only a handful of primitive *intrinsics* (the integer hash and the
lattice noise kernels) and the pass kernels have an implementation per backend.
`fbm`, `ridged`, `curl`, SDF booleans, `normal_from_height`, `gradient_map` and the
rest are written in IR, so both backends compute them the same way by construction.

## Key decisions

One line each; the pages linked give the reasons in full.

- **Graphs are text.** The `.isoline` file is the source of truth and the canvas only
  reads and writes it, so graphs diff, merge and review like code, and every editor
  action is a text edit and one undo step.
- **Editor metadata lives in the source, as attributes.** `#[pos]` makes moving a node
  a one-line diff, and attributes never change the compiled program, so they can
  never break a bake.
- **The CPU backend is the bit-identical reference.** It uses `libm`, integer hashes
  and no data-dependent reductions, so its output is the same on every machine; golden
  images come from it, and the GPU is checked against it within a tolerance
  ([Backends](backends.md)).
- **One semantics, lowered once.** Builtins lower to IR in one place, and only
  intrinsics and pass kernels are written twice, which keeps the backends from
  drifting apart.
- **Blocks and functions are inlined by the checker.** A block graph and its flat
  form compile to identical IR, so blocks add structure for the editor without adding
  an evaluation rule ([The compiler](compiler.md#blocks-and-functions)).
- **Define before use.** Names must be defined above their use, which keeps files
  readable top to bottom and makes cycles impossible; the editor hoists definitions
  when you wire upwards.
- **Params that do not shape the program are GPU uniforms.** Dragging such a slider
  rewrites a uniform buffer instead of compiling a pipeline, while the CPU still folds
  every param ([The compiler](compiler.md#params-as-uniforms)).
- **Passes are explicit stages.** Blur, distance transforms and erosion run as passes
  of a stage DAG, with a visible `pass` item for choosing a grid; the language still
  has no loops ([Passes](passes.md)).
- **No automatic splitting of oversized GPU stages.** A stage over the adapter's
  binding or texture limits fails before the bake with a clear error and the CPU bakes
  it; splitting would cost memory and passes for graphs real examples don't reach.
- **The CLI comes first; MCP is a thin adapter.** Every capability is a command, and
  `isoline mcp` derives its tools from the clap tree and runs the same code, so there
  is no second implementation to drift ([The editor](editor.md#mcp)).
- **Edits are shared code.** The graph model and every structural edit live in
  `isoline-edit`, with no GUI dependency, so the canvas, `isoline graph` and live
  edits write the same bytes.
- **One GPU device per process.** Every caller shares one wgpu device and its
  pipeline cache; several devices in one process caused stalls
  ([Backends](backends.md#one-device-per-process)).
- **The editor is a separate binary.** The CLI never links windowing code, so the
  headless path builds and runs anywhere; `isoline edit` starts the editor.
- **The live session is local only.** The editor listens on a named pipe or Unix
  socket guarded by a per-user token, never on the network, and the user can switch
  external access to read-only or off.
- **Conventions chosen for textures.** Noise returns [0, 1]; the origin is top left
  with v pointing down; tiling is on by default; per-node seeds are explicit;
  `smoothstep` and `step` take the value first so they read well in pipes.

## Crates

```text
isoline/
├─ crates/
│  ├─ isoline-core/      types, scalar IR, builder (CSE, folding), DCE, scalar semantics,
│  │                     noise intrinsics, staged IR, sampling, kernel definitions
│  ├─ isoline-lang/      lexer, parser, AST, diagnostics, builtin catalogue, checker,
│  │                     lowering, formatter, colour and path helpers
│  ├─ isoline-cpu/       batch IR evaluator, stage runner and kernels, rayon baking
│  ├─ isoline-gpu/       headless wgpu context, WGSL codegen and prelude, kernels,
│  │                     banded and staged bakes, memory budget, timing, health
│  ├─ isoline-io/        PNG and EXR writers and readers, encodings, packing, manifest
│  ├─ isoline-edit/      graph model and structural text edits (no egui), shared by
│  │                     the editor, `isoline graph`, live edits and the LSP
│  ├─ isoline-lsp/       the language server (`isoline lsp`)
│  ├─ isoline-session/   the live session: protocol, endpoint, session files, client
│  ├─ isoline-cli/       the `isoline` binary and library: every command, MCP
│  └─ isoline-editor/    the `isoline-editor` binary: the egui editor
├─ editors/vscode/       a minimal VS Code extension: TextMate grammar and LSP client
├─ examples/             sample graphs, also used by tests
├─ tests/                golden images, pass graphs, test images
└─ docs/                 this book
```

Dependencies point one way: `core ← lang ← {cpu, gpu} ← io ← {cli, editor}`. Nothing
below `cli` and `editor` depends on a windowing crate, so the headless path never
links winit.

## Testing

- **Unit tests**: lexer and parser (including error recovery and span accuracy),
  checker diagnostics, IR folding, CSE and DCE, and the editor's pure modules.
- **Intrinsic tests**: periodicity (`f(u) == f(u + 1)` exactly, in tile mode) for
  every lattice noise; value ranges; hash quality.
- **Golden images**: each example is baked at 128² by the CPU backend and compared
  byte for byte with `tests/golden/*.png`. `ISOLINE_BLESS=1` regenerates them, and
  the diffs show up in review because they are images.
- **CPU/GPU cross-checks**: the same graphs on the GPU, compared within a tolerance
  ([Backends](backends.md#keeping-the-backends-in-agreement)). They run whenever an
  adapter is available, software adapters included, and are skipped otherwise.
- **Seam tests**: every example's opposite borders are compared to prove it tiles.
- **Determinism**: bakes with different thread counts are compared.
- **CLI tests**: the binary on fixtures, checking exit codes and files.
- **Docs tests**: the generated reference pages are compared with the code, and every
  `.isoline` snippet in the docs is either an example or compiled.

[CONTRIBUTING.md](https://github.com/sakumaboo/isoline/blob/main/CONTRIBUTING.md)
says where the tests for each part live.

## Roadmap

Not built yet:

- **3D**: tileable 3D noise (`perlin3`, `worley3`, `simplex3`), volume slices and
  volume outputs.
- **Compressed output**: KTX2 and DDS with BC1/3/4/5/7 and ASTC, behind a feature
  flag, and mip chains generated with wrap addressing for tileable outputs.
- **Engine integrations**: a Unity ScriptedImporter and a Godot import plugin that
  read `.isoline` files directly (through the CLI or a C ABI), and an Unreal
  commandlet.
- **Text glyphs**: `glyph(p, "A", size)` as pure IR, from an embedded public-domain
  stroke font (Hershey simplex) stored as a const table of polylines, so glyphs tile
  and both backends agree.
- **More multi-pass operators**: flood fill and connected components (iterative label
  propagation, which fits the same gather-only kernel model).
- **Pass improvements**, when a graph needs them: bicubic sampling, `f16` storage,
  blurring large radii by downsampling, a lower-envelope row stage for the distance
  transform on the CPU, more erosion steps per GPU submission, an on-disk pass cache,
  and splitting oversized GPU stages.
- **Language**: generic `fn` parameters, `fn`s as arguments (`scatter(ring, …)`),
  and order-independent top-level items with cycle detection. None of these would
  change the meaning of a valid file.
- **GPU start-up**: a persistent pipeline cache on disk, to speed up the first bake.
