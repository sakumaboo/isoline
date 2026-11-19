# isoline

A node-based, math-first SDF & procedural texture generator.

- Rust + wgpu + egui
- Graphs are text (diffable, scriptable); the node editor is a view of that text
- 100% headless CLI baking for CI and game build pipelines
- Tileable 2D/3D noise and SDF patterns
- PNG / EXR / KTX2 / DDS output with channel packing

Status: pre-alpha. The language, CPU and GPU backends, PNG/EXR output and the CLI work;
see [`docs/DESIGN.md`](docs/DESIGN.md) for the design and roadmap.

```console
$ isoline build examples/bricks.isoline --size 1024 --backend cpu
  compiled  examples/bricks.isoline   4 outputs · 336 ops  (0.3 ms)
     baked  bricks   cpu · 1024×1024  (85 ms)
     wrote  out/bricks_height.png  out/bricks_normal.png  out/bricks_albedo.png  out/bricks_orm.png
```

Commands: `build`, `check [--seams]`, `watch`, `ir [--emit wgsl]`, `nodes`, `init`, `edit`.

`isoline edit FILE` (or `isoline-editor FILE`) opens the terminal-styled editor: code
with inline diagnostics, a live preview with tiling and channel views, params whose
sliders rewrite the literals in the source, a graph view and a `:`-command line.
Press `?` inside it for keys.

Every builtin is documented in [`docs/nodes.md`](docs/nodes.md), which is generated from
the compiler's catalogue (`isoline nodes NAME` shows one in the terminal).
`isoline build --backend cpu` is bit-identical on every platform and is what the golden
tests use.
