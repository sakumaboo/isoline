<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="img/logo-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="img/logo-light.png">
    <img src="img/logo-light.png" alt="The isoline logo: an i cut out of a rounded tile, laid along its diagonal" width="112" height="112">
  </picture>
</p>

# isoline

isoline makes procedural textures and signed distance fields (SDFs) from small text
files. A graph is a `.isoline` file in a small, typed language: noises, shapes,
filters and named outputs. isoline compiles it and bakes it to PNG or EXR images,
headless on the command line or live in a node editor that edits the same text.

![The node editor: a block graph of bricks, with the mask block selected and its thumbnail](img/editor-canvas.png)

## Where to start

These docs have four parts. Pick the one that fits what you need.

- **New to isoline?** Follow [Getting started](getting-started.md). It installs
  isoline, makes a project, changes a graph in the editor and bakes it.
- **Doing a task?** The guides each cover one job:
  - [Using the editor](guides/editor.md): the canvas, nodes, wiring, previews and
    the code pane;
  - [Baking from the command line](guides/cli.md): build, check, format, watch,
    the project manifest and incremental builds;
  - [Passes](guides/passes.md): blur, distance transforms and erosion;
  - [Tiling and outputs](guides/tiling-and-outputs.md): seamless textures, file
    formats and channel packing;
  - [Scripts and agents](guides/agents.md): editing graphs from scripts, driving
    the running editor, and MCP;
  - [Editor setup](guides/editor-setup.md): VS Code, Neovim and other editors
    through the language server.
- **Looking something up?** The reference pages are complete and terse:
  - [The language](reference/language.md): syntax, types, blocks, functions,
    attributes, formatting and diagnostics;
  - [Builtins](reference/builtins.md): every function you can call;
  - [CLI commands](reference/cli.md): every command and flag;
  - [Editor keys](reference/editor-keys.md): every key and mouse action;
  - [Session protocol](reference/session-protocol.md): the JSON of `isoline graph`,
    the live session and MCP.
- **Contributing?** [Design](design/overview.md) explains the architecture and the
  reasons behind it. The repository's
  [CONTRIBUTING.md](https://github.com/sakumaboo/isoline/blob/main/CONTRIBUTING.md)
  covers the workflow.

## In one example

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

`isoline build cells.isoline` writes one image per `out`:

![The three outputs of cells.isoline: height, normal map and albedo](img/cells.png)
