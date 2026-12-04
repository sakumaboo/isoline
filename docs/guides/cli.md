# Baking from the command line

`isoline` bakes graphs without a window, so it fits in scripts, CI jobs and game
build pipelines. This guide covers the everyday commands. [CLI commands](../reference/cli.md)
lists every command and flag.

| Command | What it does |
|---|---|
| `isoline build [PATHS]` | Bake graphs, or every target in `isoline.toml`; skip targets that are up to date. |
| `isoline check [PATHS]` | Parse and type-check; print diagnostics. `--seams` also measures tiling seams. |
| `isoline fmt [PATHS]` | Rewrite graphs in canonical form. `--check` only reports. |
| `isoline watch [PATHS]` | Rebuild whenever a graph, an image it reads or the manifest changes. |
| `isoline init [DIR]` | Write an `isoline.toml` and an example graph. |
| `isoline nodes [NAME]` | List builtins, or show one's signature and docs. |
| `isoline nodes FILE [NAME]` | List a graph's blocks and `fn`s, with signatures and `#[doc]`. |
| `isoline ir FILE` | Print the optimised IR, or with `--emit wgsl` the GPU shader. |
| `isoline edit [FILE]` | Open the editor. |
| `isoline lsp` | Run the language server ([Editor setup](editor-setup.md)). |
| `isoline graph …`, `isoline session …`, `isoline mcp` | Edit graphs and drive the editor from scripts ([Scripts and agents](agents.md)). |
| `isoline self-update --from REPO` | Reinstall from a clone, even while isoline runs ([Getting started](../getting-started.md#update)). |

## Bake a graph

```console
$ isoline build examples/bricks.isoline --size 1024 --backend cpu
  compiled  examples/bricks.isoline   4 outputs · 336 ops  (0.3 ms)
     baked  bricks   cpu · 1024×1024  (85 ms)
     wrote  out/bricks_height.png  out/bricks_normal.png  out/bricks_albedo.png  out/bricks_orm.png
```

- `PATHS` are graph files or folders. With no paths, `build` bakes every target of
  the nearest `isoline.toml` (see [the manifest](#the-project-manifest)).
- `--size N` or `--size WxH` sets the image size (default 1024).
- `--out DIR` sets the folder (default `./out`, or the manifest's `out_dir`). Files
  are named `{graph}_{output}.{ext}`.
- `--format png|exr` and `--bits 8|16|32` choose the encoding; see
  [Tiling and outputs](tiling-and-outputs.md#outputs-and-file-formats) for the
  defaults per output type.
- `--seed N` is a global seed mixed into every node.
- `--force` bakes even when the outputs are up to date.

### Choose a backend

`--backend auto|cpu|gpu`. `auto`, the default, uses the GPU when an adapter is
available and the CPU otherwise.

The GPU line of a build names the adapter, its graphics backend and, on DX12, the
shader compiler: `gpu  NVIDIA GeForce RTX 4060 (Vulkan)`. isoline prefers hardware
over software, discrete over integrated, and Vulkan or Metal over DX12 over GL. Set
`WGPU_BACKEND` (`vulkan`, `dx12`, `metal`, `gl`, or a comma-separated list) or
`WGPU_ADAPTER_NAME` (part of the adapter's name) to choose another; see
[Choosing an adapter](../design/backends.md#choosing-an-adapter).

| Backend | Guarantee |
|---|---|
| CPU, on any machine, OS and thread count | Bit-identical images. |
| GPU, on one adapter and driver | Bit-identical images. |
| GPU against CPU, or across GPU vendors | Equal within a small tolerance, not bit for bit. |

So use `--backend cpu` for files you commit or content-hash; pin it in the manifest
with `backend = "cpu"`. Use the GPU for speed. Opening a GPU takes a few hundred
milliseconds and compiling a pipeline up to a second, so for one-shot bakes at 1024²
or less the CPU is often faster end to end. The GPU wins at large sizes, with many
targets, and in the editor.

A GPU bake of a graph with [passes](passes.md) checks its peak memory before it
starts. Over the budget (4 GiB on a discrete GPU, 2 GiB on other adapters) it fails
and names the largest passes. Set `ISOLINE_GPU_MEMORY_MIB` to change the budget.

### Bake one output, or any value

`--only NAME[,NAME…]` bakes a subset. A name is an `out`, or any other value of the
graph: a top-level `let`, a param, or a block output written `block.output` (a block
with one output also by its own name). A plain name is looked up as an `out` first,
then a block output, a `let`, a param. When names clash, a prefix picks the kind:
`out:NAME`, `let:NAME` or `param:NAME`. So `--only height,let:height` bakes both the
`out` and the `let` called `height`.

```console
$ isoline build examples/bricks_blocks.isoline --only mask,shape.s --size 512 --backend cpu
  compiled  examples/bricks_blocks.isoline   2 outputs · 73 ops  (0.6 ms)
     baked  bricks_blocks   cpu · 512×512  (6.4 ms)
     wrote  out/bricks_blocks_mask.png  out/bricks_blocks_shape.s.png
```

A value that is not an `out` is written like one, as `<graph>_<name>.<ext>`, with
the name as you gave it and `:` written as `-` (`bricks_blocks_mask.png`,
`bricks_blocks_let-height.png`). A baked `let` is
the same pixels as an `out` of the same value. A name that matches nothing is a
usage error, E0901 (exit 2), which lists the valid names.

Without `--only`, `build` skips the outputs the graph marks preview-only
(`#[export(false)]`); `--only` bakes them when named.

### Sizes and the multiplier

`--size` is the bake size; an output with its own `#[size(W, H)]` keeps that size.
`--scale F` multiplies every output's size, so `--scale 0.25` gives quick previews
and `--scale 2` final bakes from one graph. Outputs that share a size share a bake.
The `artifact` JSON events give each file's `width` and `height`. See
[Per-output export](tiling-and-outputs.md#per-output-export-preview-only-outputs-and-sizes)
for the rules.

### Params

`--param NAME=VALUE` overrides a param for one run; repeat it for several.

| Param type | Example |
|---|---|
| `int`, `float` | `--param scale=8` (`true` and `false` count as 1 and 0) |
| `vec2`, `vec3`, `vec4` | `--param offset=0.1,0.0` (one number splats to every component) |
| `color` | `--param tint=#ffcd75` (sRGB, as in the source), or three or four linear components |

A value with the wrong number of components is E0308; a name the graph does not
have is E0209.

### Check seams by eye

`--tile N` or `--tile NxM` (each 1 to 16) also writes a contact sheet next to each
file, `NAME.tiled.png`: the output repeated N across and M down. `isoline check
--seams` measures seams numerically instead, and exits 1 when an output does not
tile. It measures at 256² unless `--size` says otherwise, such as `--size 512x256`
for a 2:1 texture ([Non-square outputs](tiling-and-outputs.md#non-square-outputs)).

## Check and format

`isoline check` parses and type-checks graphs without baking them, and prints every
diagnostic with its source:

```text
error[E0203]: unknown argument `octave` for `fbm`
   ╭─[examples/cells.isoline:4:32]
   │
 4 │ let warped = fbm(uv, freq=4, octave=5)
   │                              ───┬──
   │                                 ╰── did you mean `octaves`?
───╯
```

`isoline fmt` rewrites graphs in canonical form; see
[Formatting](../reference/language.md#formatting) for the rules. `fmt --check`
writes nothing and exits 1 when a file would change, for CI. `fmt --paths relative`
or `--paths absolute` also rewrites every path argument (`image("…")`) relative to
the graph's folder or absolute; a file on another drive stays absolute.

## Inspect a graph

- `isoline nodes` lists every builtin; `isoline nodes fbm` shows one. The same
  information is on the [Builtins](../reference/builtins.md) page.
- `isoline nodes FILE.isoline` lists the file's blocks and `fn`s in source order, each
  with its signature and `#[doc]`; `isoline nodes FILE NAME` shows one, with its line
  (an unknown name suggests the nearest one). A block's signature is
  `block NAME(IN: TYPE = BINDING, …) -> OUT: TYPE`, with port types the checker
  inferred filled in. `--json` prints `{"file", "nodes": […]}` (an array for one
  name); each node has `kind`, `name`, `signature`, `doc`, `file`, `line`, and
  `inputs` / `outputs` (`name`, `type`, `binding`) for a block, or `params` (`name`,
  `type`, `default`) and `returns` for a `fn`. For a builtin, `--json` gives `kind`,
  `name`, `category`, `signature` and `doc`. A first argument ending in `.isoline`
  is a file; anything else is a builtin.
- `isoline ir FILE` prints the optimised program; `--emit wgsl` prints the GPU
  shader (one per stage for a graph with passes).
- `isoline graph show FILE` prints the graph as the editor's canvas shows it; see
  [Scripts and agents](agents.md).

## The project manifest

`isoline.toml` describes a project's targets. `isoline build` and `isoline watch`
with no paths build every target of the nearest manifest, searching upwards from the
current folder; `--manifest FILE` names one. A graph given as a path that the
manifest has a `[[target]]` for is baked as that target (its folder, size, params
and file names), so `isoline build graphs/x.isoline` writes the same files as
`isoline build`; flags such as `--size` or `--param` still apply on top. Other
graphs given as paths are baked with the manifest's `[defaults]` merged in.

```toml
[project]
name    = "my-game-materials"
out_dir = "assets/textures/generated"

[defaults]
size    = 1024
backend = "cpu"        # canonical for committed files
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

- A target's `params` take a number or boolean, an array of numbers for a vector
  (`offset = [0.1, 0.0]`), or a string in `--param` syntax (`tint = "#ffcd75"`,
  `offset = "0.1,0.0"`). Anything else is a usage error naming the param.
- `only` picks outputs, as `--only` does; `[target.outputs.NAME]` sets an output's
  `format`, `bits`, `file` and `size` (`size = 512` or `size = "2048x1024"`).
  Both override the graph's `#[export]` and `#[size]` (see
  [Per-output export](tiling-and-outputs.md#per-output-export-preview-only-outputs-and-sizes)).
- Dotted keys work too: `outputs.height.format = "exr"` is the same as the table
  above. The editor's File → Export… writes targets this way when you tick
  **Remember settings**.

### Incremental builds

`build` skips a target whose outputs all exist and whose *build key* has not
changed. The key covers the isoline version, the optimised program (which reflects
the source, params, seed and size), the requested backend, and each output's path,
format and bit depth. Edits that don't change the program, such as comments or
reformatting, don't cause a rebake. The program names each image input by a hash of
its content, so changing an image rebakes the graphs that read it. Stamps live in
`<out_dir>/.isoline/<graph>.stamp`. Files whose bytes did not change are not
rewritten, so build systems see no spurious changes.

### Watch mode

`isoline watch` watches the graphs, the images they read and the manifest. It waits
100 ms for writes to settle, rebuilds only the affected targets, prints one line per
rebuild and keeps running through errors. It takes the same options as `build`,
including `--only` and `--tile`.

## Output and exit codes

- Human output has an aligned verb column (`compiled`, `baked`, `wrote`, `warning`,
  `error`) and a progress bar when stderr is a terminal. `NO_COLOR` turns colour off.
- `--message-format json` prints one JSON object per line, per diagnostic and per
  file written, for build systems. Every command that reports results takes it.
  A diagnostic is `{"type": "diagnostic", "severity", "code", "message", "file",
  "primary", "rendered", …}`; for `--only` errors `primary` is `null` and
  `valid_names` lists `outputs`, `lets`, `params` and `block_outputs`.
  A build that opens the GPU reports it as `{"type": "gpu", "adapter", "backend",
  "device_type", "driver", "software", "shader_compiler", "chosen_by", "open_ms"}`.
- Exit codes are the same for every command:

| Code | Meaning |
|---|---|
| `0` | Success. |
| `1` | Diagnostics: the graph has errors (or `fmt --check` / `check --seams` failed). |
| `2` | Usage error: a bad flag, an unknown `--only` name, a bad `--param`. |
| `3` | I/O or GPU failure. |

## Environment variables

| Variable | Effect |
|---|---|
| `NO_COLOR` | Plain output, without colour. |
| `ISOLINE_GPU_MEMORY_MIB` | The GPU memory budget for graphs with passes, in MiB. |
| `WGPU_BACKEND` | Only consider these GPU backends: `vulkan`, `dx12`, `metal`, `gl` (comma-separated). |
| `WGPU_ADAPTER_NAME` | Only consider GPU adapters whose name contains this (case-insensitive). |
| `WGPU_DX12_COMPILER` | DX12's shader compiler: `fxc` (the default unless a `dxcompiler.dll` is next to isoline), or `dxc` to load `dxcompiler.dll` from `PATH`. |
| `ISOLINE_SESSION_DIR` | Where running editors write their session files ([Scripts and agents](agents.md)). |
| `ISOLINE_PROFILE` | `1`: the editor logs one line per preview bake to stderr. |
