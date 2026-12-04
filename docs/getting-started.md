# Getting started

This tutorial takes you from installing isoline to your first baked texture. You
will make a project, change its graph in the editor, and bake it on the command
line. It takes about fifteen minutes.

## Install

isoline is built from source. You need [Rust](https://www.rust-lang.org/tools/install)
1.95 or newer.

```console
$ git clone https://github.com/sakumaboo/isoline
$ cd isoline
$ cargo install --path crates/isoline-cli
$ cargo install --path crates/isoline-editor
```

This installs two programs: `isoline`, the command-line tool, and `isoline-editor`,
the editor. Check that the first one runs:

```console
$ isoline --version
isoline 0.2.1
```

### Update

To update, pull and install again. On Windows, use the install script:

```console
> git pull
> scripts\install.ps1
```

A plain `cargo install` fails on Windows with `Access is denied. (os error 5)`
while anything runs from the installed binaries: `isoline mcp` (started by each
Claude Code or other MCP client session that registered it), `isoline lsp` (started
by VS Code and other editors) or an open `isoline-editor`. Windows does not let a
running `.exe` be overwritten, but it does let one be renamed. The script renames
`isoline.exe` and `isoline-editor.exe` in cargo's bin folder to
`<name>.old-<timestamp>`, then runs `cargo install` for both. Programs that are
running keep working from the renamed file. isoline deletes the renamed copies the
next time it starts after they exit. If cargo fails, the script puts the old
binaries back.

- `scripts\install.ps1 -NoEditor` installs only `isoline`, `-Root DIR` installs
  under another folder (as `cargo install --root` does), and any other argument goes
  to `cargo install` (`--locked`). `scripts/install.sh` takes the same arguments
  (`--no-editor`, `--root DIR`) for Git Bash, Linux and macOS. On Linux and macOS a
  plain `cargo install` works too.
- `isoline self-update --from PATH` does the same from an installed `isoline`, with
  `PATH` the clone of the repository (`.` by default).

The programs that were running are still the old version. A running MCP server
says so: every tool result carries a `stale_binary` field
([MCP clients](guides/agents.md#mcp-clients)). Reconnect it (in Claude Code, run
`/mcp`, then reconnect isoline). The language server shows a message: restart it
([Editor setup](guides/editor-setup.md#vs-code)). Reopen the editor.

## Make a project

Make an empty folder and run `isoline init` in it:

```console
$ mkdir textures
$ cd textures
$ isoline init
   created  ./isoline.toml
   created  ./graphs/example.isoline
      next  run `isoline build` (or `isoline watch`) in this directory
```

`graphs/example.isoline` is a graph: a text file that describes a texture.
`isoline.toml` is the project's manifest: it lists the graphs to bake and how.

## Bake it

```console
$ isoline build
  compiled  graphs/example.isoline   3 outputs · 335 ops  (0.7 ms)
     baked  example   cpu · 1024×1024  (135 ms)
     wrote  out/example_height.png  out/example_normal.png  out/example_BaseColor.png
```

The graph has three outputs, so the bake wrote three images to `out/`: a height map,
a normal map and a colour texture. The manifest names the colour one
`example_BaseColor.png`. Every image tiles: put two side by side and there is no
seam.

Run `isoline build` again. Nothing has changed, so nothing is baked:

```console
$ isoline build
  compiled  graphs/example.isoline   3 outputs · 335 ops  (0.5 ms)
     fresh  example   up to date (3 file(s); --force to rebake)
```

## Read the graph

Open `graphs/example.isoline` in any text editor:

```isoline
// A tileable starting point: cells with a warped fbm overlay, as blocks.
#[pos(40, 60)]
param scale: int = 6 in 1..32

#[pos(300, 0), preview]
block cells(freq: int = scale, jitter: float = 0.9) -> h: float {
    worley(uv, freq=freq, jitter=jitter) |> smoothstep(0.0, 0.6) |> invert
}

#[pos(300, 200)]
block warp(freq: int = 4, amount: float = 0.02) -> v: float {
    fbm(uv, freq=freq, octaves=5).at(uv + curl(uv, freq=3) * amount)
}

#[pos(580, 80)]
let height = cells * mix(0.8, 1.0, warp)

#[pos(860, 0)]
out height = height
#[pos(860, 120)]
out normal = normal_from_height(height, strength=2.0)
#[pos(860, 240)]
out albedo = gradient_map(height, [0.0: #1a1c2c, 0.5: #5d275d, 1.0: #ffcd75])
```

- `param scale` is a number you can change without editing the graph: from the
  command line, the manifest or the editor's sliders.
- A `block` is one node in the editor. `cells` turns Worley noise into round bumps;
  `warp` is a domain-warped fBm noise. Their inputs, such as `freq: int = scale`, are
  the node's ports.
- `let height` combines them. `uv` is the coordinate of the pixel being computed,
  from 0 to 1 across the texture; every value in a graph is a function of it.
- Each `out` is an image file. `gradient_map` colours the height with three colours.
- `#[pos(…)]` and `#[preview]` are *attributes*: where the editor draws each node,
  and which nodes show a thumbnail. They don't change the images.

## Change it on the command line

Override the param for one bake, at a smaller size:

```console
$ isoline build graphs/example.isoline --param scale=12 --size 512
```

The cells are smaller now: `scale` sets how many cells fit across the texture. A
graph that has a target in `isoline.toml` is baked as that target, with the flags
on top: this writes the same files as `isoline build`, in `out/`, at 512². Run
`isoline watch` in a second terminal, and every time you save the graph it bakes
again.

## Change it in the editor

Open the graph in the editor:

```console
$ isoline edit graphs/example.isoline
```

The node canvas is on the left and the preview on the right, with the params under
it.

1. **Look at the outputs.** Press `1`, `2` and `3` to switch the preview between
   `height`, `normal` and `albedo`. Press `t` to show the texture tiled 2×2; the
   tiles meet without a seam.
2. **Move a slider.** In the params pane, drag the `scale` slider. The preview
   updates as you drag.
3. **Change a node's value.** On the `cells` node, drag the `jitter` value to the
   left. Lower jitter lines the cells up in a grid.
4. **Add a node.** Hover the output port on the right of the `warp` node and click
   the `+` that appears. Type `invert` and press `Enter`. A new node is added, wired
   from `warp`.
5. **Wire it in.** Drag from the new node's output port onto the `warp` row of the
   `height` node, anywhere on the row: its name or the dot at its left. Now `height`
   uses the inverted warp: `let height = cells * mix(0.8, 1.0, invert_1)`.
6. **See the text.** Press `e` to open the code pane. Every change you made is a
   line of text: the node you added is a `let` that calls `invert` on `warp`, its
   `#[pos]` holds where it sits, and `height` now reads it. Press `e` again to close
   the pane.
7. **Undo.** Press `Ctrl+Z` to undo the last change, and `Ctrl+Shift+Z` to redo it.
8. **Save.** Press `Ctrl+S`.

Press `?` at any time for the list of keys and mouse actions.

## Bake from the editor

Press `F5`. The editor bakes every output to disk exactly as `isoline build` does
for the graph's target in `isoline.toml`: the same folder, size and file names
(`out/example_BaseColor.png`).
For more control, press `Ctrl+Shift+E` (File → Export…): choose a folder, a size
(square or not, such as 2048×1024),
which outputs, PNG or EXR, and the bit depth. Tick **Remember settings** to save
these choices in `isoline.toml`, so that `isoline build` reproduces the export.

## Next steps

- [The editor guide](guides/editor.md) covers the canvas, nodes, wiring, previews and
  the code pane.
- [The CLI guide](guides/cli.md) covers baking, checking, formatting, the manifest
  and incremental builds.
- [The language reference](reference/language.md) specifies the language, and
  [Builtins](reference/builtins.md) lists every function.
- The repository's [`examples/`](https://github.com/sakumaboo/isoline/tree/main/examples)
  folder has more graphs to read and change, among them `logo.isoline`, the isoline
  logo: SDF shapes in a graph that sets `tile = false`.
