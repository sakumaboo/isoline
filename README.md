# isoline

A node-based, math-first SDF & procedural texture generator.

- Graphs are text (diffable, reviewable, scriptable); the node editor is a view of that text
- 100% headless CLI baking for CI and game build pipelines
- Tileable noise (value, Perlin, simplex, Worley, fBm) and 2D SDF patterns
- PNG / EXR output with channel packing; CPU backend bit-identical everywhere, GPU via wgpu
- Rust + wgpu + egui; MIT OR Apache-2.0

Status: **0.1 MVP** (pre-release). The language, CPU and GPU backends, PNG/EXR output,
the CLI and the editor work. 3D noise and volumes, KTX2/DDS/BCn output and engine
importers are on the roadmap in [`docs/DESIGN.md`](docs/DESIGN.md), which is the design
document and source of truth.

## A graph

```text
// a trimmed-down examples/cells.isoline
param scale: int = 6 in 1..32

let cells  = worley(uv, freq=scale, jitter=0.9)
let height = cells |> smoothstep(0.0, 0.6) |> invert

out height = height
out normal = normal_from_height(height, strength=2.0)
out albedo = gradient_map(height, [0.0: #1a1c2c, 0.5: #5d275d, 1.0: #ffcd75])
```

## CLI

```console
$ isoline build examples/bricks.isoline --size 1024 --backend cpu
  compiled  examples/bricks.isoline   4 outputs · 336 ops  (0.3 ms)
     baked  bricks   cpu · 1024×1024  (85 ms)
     wrote  out/bricks_height.png  out/bricks_normal.png  out/bricks_albedo.png  out/bricks_orm.png
```

| Command | |
|---|---|
| `isoline build [PATHS]` | bake graphs (or every target in `isoline.toml`); skips up-to-date targets |
| `isoline check [--seams]` | type-check; `--seams` measures tiling seams numerically |
| `isoline fmt [--check]` | canonical formatting (idempotent, keeps comments) |
| `isoline watch` | rebuild on change |
| `isoline init` | create `isoline.toml` and an example graph |
| `isoline nodes [NAME]` | builtin reference ([`docs/nodes.md`](docs/nodes.md) is generated from it) |
| `isoline ir FILE [--emit wgsl]` | dump the optimised IR or the generated shader |
| `isoline edit [FILE]` | open the editor |

Every command takes `--message-format json` where it reports results, and exits with
0 (ok), 1 (diagnostics), 2 (usage) or 3 (I/O / GPU).

## Editor

`isoline edit FILE` (or `isoline-editor FILE`) opens a terminal-styled editor: code
with inline diagnostics, a live preview with tiling and channel views, params whose
sliders rewrite the literals in the source, a graph view whose wiring edits are text
edits, and a `:`-command line. Press `?` inside it for keys.

## Building

Rust 1.95 or newer. `cargo build --release` produces `isoline` and `isoline-editor`;
`cargo test --workspace` runs everything, including golden-image and CPU/GPU
cross-check tests (skipped when no GPU adapter is available). See
[`CONTRIBUTING.md`](CONTRIBUTING.md).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.
