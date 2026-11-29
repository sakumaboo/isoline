<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/img/logo-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/img/logo-light.png">
    <img src="docs/img/logo-light.png" alt="The isoline logo: an i cut out of a rounded tile, laid along its diagonal" width="112" height="112">
  </picture>
</p>

# isoline

isoline makes procedural textures and signed distance fields (SDFs) from small text
files. You write a graph of noises, shapes and filters in a typed language, and
isoline bakes it to PNG or EXR images: on the command line for build pipelines, or
live in a node editor.

- **Graphs are text.** A `.isoline` file diffs, merges and reviews like code. The
  node editor is a view of that text: every canvas action is a text edit.
- **Headless and deterministic.** `isoline build` needs no window and no GPU. The CPU
  backend gives bit-identical images on every machine; the GPU backend (wgpu) is
  faster.
- **Tileable by default.** Noise, SDF patterns and filters tile exactly, so every
  output repeats without seams.
- **Built for game pipelines.** Many outputs per graph, channel packing, a project
  manifest, incremental builds, JSON output and exit codes for build systems.
- **Scriptable.** Scripts and AI agents edit graphs with the same code as the
  editor (`isoline graph`), drive a running editor (`isoline session`), or connect
  over MCP (`isoline mcp`).

![The node editor: a block graph of bricks, with the mask block selected and its thumbnail](docs/img/editor-canvas.png)

Status: **0.1, pre-release.** The language, the CPU and GPU backends, PNG and EXR
output, the CLI and the editor work. 3D noise, compressed texture formats and engine
importers are not built yet.

## Install

isoline is not on crates.io yet. Build it from source with Rust 1.95 or newer:

```console
$ git clone https://github.com/sakumaboo/isoline
$ cd isoline
$ cargo install --path crates/isoline-cli      # the `isoline` command
$ cargo install --path crates/isoline-editor   # the editor, `isoline-editor`
```

To update on Windows while isoline runs (an MCP client, VS Code or the editor), use
`scripts\install.ps1` instead: see [Getting started](docs/getting-started.md#update).

## An example

```isoline
// examples/cells.isoline — cellular height with a curl-warped fbm overlay
param scale: int = 6 in 1..32

let cells = worley(uv, freq=scale, jitter=0.9)
let height = cells |> smoothstep(0.0, 0.6) |> invert
let warped = fbm(uv, freq=4, octaves=5).at(uv + curl(uv, freq=3) * 0.02)

out height = height * mix(0.8, 1.0, warped)
out normal = normal_from_height(height, strength=2.0)
out albedo = gradient_map(height, [0.0: #1a1c2c, 0.5: #5d275d, 1.0: #ffcd75])
```

```console
$ isoline build examples/cells.isoline --size 512 --backend cpu
  compiled  examples/cells.isoline   3 outputs · 147 ops  (0.4 ms)
     baked  cells   cpu · 512×512  (17 ms)
     wrote  out/cells_height.png  out/cells_normal.png  out/cells_albedo.png
```

![The three outputs of cells.isoline: height, normal map and albedo](docs/img/cells.png)

Open the same file in the editor with `isoline edit examples/cells.isoline`. The
[`examples/`](examples) folder has more graphs: bricks, marble, shapes, outlines
from a distance transform, an eroded terrain, and isoline's own logo
(`logo.isoline`, a graph that turns tiling off).

![outline.isoline and terrain.isoline: islands outlined from their distance field, and a blurred, eroded terrain](docs/img/passes.png)

## Documentation

The documentation is in [`docs/`](docs/README.md), in four parts:

- **[Getting started](docs/getting-started.md)**: a tutorial from install to your
  first baked texture, in the editor and on the command line.
- **Guides**, for tasks: [the editor](docs/guides/editor.md),
  [the CLI](docs/guides/cli.md), [passes](docs/guides/passes.md),
  [tiling and outputs](docs/guides/tiling-and-outputs.md),
  [scripts and agents](docs/guides/agents.md) and
  [editor setup (VS Code, LSP)](docs/guides/editor-setup.md).
- **Reference**: [the language](docs/reference/language.md),
  [builtins](docs/reference/builtins.md), [CLI commands](docs/reference/cli.md),
  [editor keys](docs/reference/editor-keys.md) and
  [the session protocol](docs/reference/session-protocol.md).
- **[Design](docs/design/overview.md)**: the architecture and the reasons behind it,
  for contributors.

To contribute, see [CONTRIBUTING.md](CONTRIBUTING.md). To report a security problem,
see [SECURITY.md](SECURITY.md).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.
