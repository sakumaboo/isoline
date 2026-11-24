# isoline

A node-based, math-first SDF & procedural texture generator.

- Graphs are text (diffable, reviewable, scriptable); the node editor is a view of that text
- 100% headless CLI baking for CI and game build pipelines
- Tileable noise (value, Perlin, simplex, Worley, fBm) and 2D SDF patterns
- Multi-pass operators: blur, distance transform, thermal and hydraulic erosion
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

let cells = worley(uv, freq=scale, jitter=0.9)
let height = cells |> smoothstep(0.0, 0.6) |> invert

out height = height
out normal = normal_from_height(height, strength=2.0)
out albedo = gradient_map(height, [0.0: #1a1c2c, 0.5: #5d275d, 1.0: #ffcd75])
```

### Blocks

A `block` is a node with named, typed **ports**. Its inputs are bound to other nodes
or to literals in the header, and its body is a closed scope that ends in its output.
`#[...]` **attributes** carry editor state such as `pos` (where the node sits on the
canvas) and `preview` (a live thumbnail). The text stays the source of truth: the
canvas only reads and writes it, and a block graph compiles to exactly the same
program as its flat form.

```text
// from examples/bricks_blocks.isoline
#[pos(320, 80), doc("Chipped brick distance field")]
block shape(rows: int = rows, cols: int = cols, gap: float = gap) -> s: sdf {
    let b = bricks(uv, rows=rows, cols=cols, offset=0.5, gap=gap) // sdf, per-brick local
    let chip = fbm(uv, freq=16, octaves=4) * 0.04
    (b + chip) |> round(0.01)
}

#[pos(600, 80), preview]
block mask(d: sdf = shape, soft: float = 0.004) -> m: float {
    d |> fill(soft=soft)
}

#[pos(880, 80)]
let height = mask * (0.85 + 0.15 * perlin(uv, freq=24))
```

The language, blocks included, is specified in [`docs/DESIGN.md`](docs/DESIGN.md) §5.

### Passes

Most nodes are pure functions of `uv`, compiled into one shader. Some operators need
a field's values stored on a grid and read back: a blur, a distance transform, an
erosion simulation. These **multi-pass** builtins run as passes, and a `pass` item
stores any field on its own grid (`with res=256`). The CPU and GPU backends bake them
the same way, and the editor caches each pass between edits.

```text
// from examples/outline.isoline
let land = fbm(uv, freq=3, octaves=5)
let coast = distance_transform(land, threshold=level) // exact signed distance

out sdf = coast
out albedo = mix(mix(sea, ground, coast |> fill(soft=0.001)), #f4f4f4, coast |> outline(width, soft=0.001))
```

![outline.isoline and terrain.isoline: islands outlined from their distance field, and a blurred, eroded terrain](docs/img/passes.png)

`examples/terrain.isoline` blurs ridged noise, then weathers and carves it with
`erode_thermal` and `erode_hydraulic`. Passes are specified in
[`docs/DESIGN.md`](docs/DESIGN.md) §19.

## CLI

```console
$ isoline build examples/bricks.isoline --size 1024 --backend cpu
  compiled  examples/bricks.isoline   4 outputs · 336 ops  (0.3 ms)
     baked  bricks   cpu · 1024×1024  (85 ms)
     wrote  out/bricks_height.png  out/bricks_normal.png  out/bricks_albedo.png  out/bricks_orm.png
```

| Command | |
|---|---|
| `isoline build [PATHS]` | bake graphs (or every target in `isoline.toml`); skips up-to-date targets. `--only` picks outputs, or bakes any `let`, param or block output (`--only terrain.height`; `let:NAME` / `out:NAME` when names clash) |
| `isoline check [--seams]` | type-check; `--seams` measures tiling seams numerically (`build --tile 2x2` writes a repeated `NAME.tiled.png` to check them by eye) |
| `isoline fmt [--check] [--paths relative\|absolute]` | canonical formatting (idempotent, keeps comments); `--paths` also writes every path argument relative to the graph or absolute |
| `isoline watch` | rebuild on change |
| `isoline init` | create `isoline.toml` and an example graph |
| `isoline nodes [NAME]` | builtin reference ([`docs/nodes.md`](docs/nodes.md) is generated from it) |
| `isoline nodes FILE [NAME] [--json]` | a graph's blocks and `fn`s, with signatures and `#[doc]` |
| `isoline ir FILE [--emit wgsl]` | dump the optimised IR or the generated shader |
| `isoline edit [FILE]` | open the editor |
| `isoline lsp` | the language server, on stdin/stdout ([editor integrations](#editor-integrations)) |
| `isoline graph show\|node\|deps\|users\|doc FILE …` | inspect a graph as the editor's canvas shows it (`--json`) |
| `isoline graph add\|rm\|rename\|mv\|wire\|unwire\|set\|dup\|promote\|inline\|materialise\|dematerialise\|collapse\|preview FILE …` | edit it as the canvas does (`--dry-run`, `--json`, `--live`); `graph apply FILE edits.json` runs several, all or nothing |
| `isoline session ls\|state\|events\|select\|focus\|mark\|snapshot\|…` | drive the open editor from outside, alongside its user ([below](#driving-the-open-editor-from-outside)) |
| `isoline mcp` | the commands above as an MCP server on stdin/stdout, for MCP clients ([below](#mcp-clients)) |

Params are `int`, `float`, `vec2`, `vec3`, `vec4` or `color`
(`param tint: color = #ffcd75`, `param offset = vec2(0.1, 0.0) in -1.0..1.0`), and
`--param` overrides any of them: `--param scale=8`, `--param offset=0.1,0.0`,
`--param tint=#ffcd75`. In `isoline.toml` a vector is an array
(`offset = [0.1, 0.0]`) and a colour a string (`tint = "#ffcd75"`).

Colours are linear RGBA. Write them as a literal (`#ff8800`, sRGB) or with a
constructor from the **color** category: `rgb(r, g, b)` (linear floats), `srgb(…)`,
`rgb8(255, 136, 0)` (8-bit, as in CSS), `hsv(h, s, v)` and `hsl(h, s, l)` (hue in
turns: 0..1 once round the wheel), `gray(v)` or `hex("#ff8800")`; each has an `…a`
form with alpha (`rgba8`, `hsva`, …). Arguments can be fields.

Every command takes `--message-format json` where it reports results, and exits with
0 (ok), 1 (diagnostics), 2 (usage) or 3 (I/O / GPU).

A GPU bake of a graph with passes checks its peak memory first and fails, naming the
largest passes, over a budget of 4 GiB (discrete GPU) or 2 GiB (other adapters); set
`ISOLINE_GPU_MEMORY_MIB` to change it.

### Agents and scripts

`isoline graph` does what the editor does to a graph, from the command line: it
runs the editor's own edit code, so a script or an AI agent never has to rewrite the
text by hand or drive the GUI. Every edit writes formatted text that compiles, or
fails and writes nothing. A loop for an agent:

```console
# 1. inspect: nodes, input rows (wired / value / default), wires, diagnostics
$ isoline graph show bricks.isoline --json
$ isoline graph node bricks.isoline mask --json      # one node: code, span, help
$ isoline graph deps bricks.isoline out:albedo --depth 2
$ isoline graph doc bricks.isoline worley            # what the editor's hover shows

# 2. edit: preview the change as a diff, then make it
$ isoline graph add bricks.isoline fbm --from mask --name detail --dry-run
$ isoline graph add bricks.isoline fbm --from mask --name detail
$ isoline graph set bricks.isoline detail.octaves 6
$ isoline graph wire bricks.isoline detail out:height
$ isoline graph apply bricks.isoline edits.json      # several edits, all or nothing

# 3. check
$ isoline check bricks.isoline --message-format json

# 4. bake any node, not only outputs, and 5. look at the PNG
$ isoline build bricks.isoline --only detail,mask --size 512 --out out/
$ open out/bricks_detail.png
```

Nodes are named as in the text (`out:NAME` for an `out` that shares a `let`'s name,
`uv@NODE` for a node's own `uv`), ports as `NODE.PORT`. With `--json` every result is
one JSON object with `"schema": 1`, and every failure `{"ok": false, "type": "error",
"message": …}`; [DESIGN §14.4](docs/DESIGN.md) documents the schema and the edit list
format.

### Driving the open editor from outside

While the user has the editor open, an external program (a script, an agent, a file
watcher, a test harness, …) can see what they see, point things out, and edit the open
buffer live, with `isoline session` and `--live`, or by speaking the JSON protocol
directly. The editor listens on a local named pipe (a Unix socket elsewhere), never the
network, and every request carries a token from a session file only the user can read.

```console
$ isoline session ls                                  # running editors
$ isoline session state --json                        # file, mode, focus, selection, cursor, view, diagnostics, bake
$ isoline session events --since 12 --wait 30         # what changed since counter 12 (long-polls)
$ isoline session focus mask                          # select and frame a node
$ isoline session mark mask --label "this blurs the edge" --ttl 60
$ isoline session mark --code 12:5-12:30 --label "typo"
$ isoline graph set bricks.isoline mask.soft 0.02 --live   # edit the buffer, not the file
$ isoline session snapshot preview --out preview.png
$ isoline session toast "softened the mask" --as claude   # shows "claude: softened the mask"
$ isoline session gpu-reset                           # new GPU device for the preview (slow or lost GPU)
```

`state`'s `bake` object describes the last preview bake, so an agent can report where
its time went: `backend`, `generation`, `ms`, `timing` (on the GPU: `open_ms`, opening
the device on the first bake or after a reset, `pipeline_ms`, `compile_ms`,
`cache_hits`, `cache_misses`, `upload_ms`, `gpu_ms`, `readback_ms`, `other_ms` (the rest:
buffers, encoding, validation, the pass cache), `submissions`, `total_ms` (the GPU bake
alone); the `_ms` parts other than `compile_ms` and `total_ms` add up to `ms`), `passes` `{run, cached}`, `thumbs_ms`, `gpu` (`adapter`,
`backend`, `device_type`, `driver`, `software`, `cached_pipelines`, `health`: `ok`,
`degraded` or `lost`, `health_detail`, `resets`), `slow` (the slow-bake hint's run) and
`error`. The status bar's bake time shows the same on hover.

A live edit is checked like any `graph` edit (it must compile) and becomes one undo
step labelled `external: …`; it is refused if it touches the lines the user is typing
in. `--as NAME` on a `graph … --live` edit, `session mark` or `session toast` puts a
name there instead (`--as claude` gives the undo step `claude: set mask.soft`), and in
the mark, the toast and the event log; a name is 1 to 32 printable characters. The
status bar shows `external: edits`; clicking it switches between allow edits,
read-only (look, don't touch) and off, for every caller. [DESIGN §14.6](docs/DESIGN.md)
documents the JSON protocol.

### MCP clients

`isoline mcp` serves the same commands to an MCP client (Claude Code, Claude Desktop,
…) over stdin/stdout. It has no logic of its own: each tool is one command, with an
input schema derived from that command's arguments, and returns the command's `--json`
output (as text and as structured content). Relative paths are relative to the
directory the client starts it in (Claude Code: the project).

- **Tools:** `check`, `build`, `fmt`, `nodes`; `graph_show`, `graph_node`,
  `graph_deps`, `graph_users`, `graph_doc` and every edit (`graph_add`, `graph_set`,
  `graph_wire`, …, `graph_apply`), with `dry_run` and `live`; `session_ls`,
  `session_state`, `session_events`, `session_select`, `session_focus`,
  `session_frame`, `session_open`, `session_preview`, `session_cursor`, `session_mode`,
  `session_mark`, `session_unmark`, `session_toast`, `session_snapshot` and
  `session_gpu_reset`. Arguments are named after the flags (`dry_run`, `param`, `as`)
  and positionals (`file`, `name`).
- **Who is asking:** marks, toasts and live edits carry the client's name from
  `initialize` (made into a valid `--as` name), so the editor shows e.g.
  `claude-code: set mask.soft`; an `as` argument overrides it.
- **Results:** a non-zero exit is a tool error whose structured content is
  `{"ok": false, "code", "message", "exit_code", "output"}`. `code` is the editor's
  error code (`not_found`, `conflict`, …), else the first error diagnostic's
  (`E0201`, …), else `diagnostics`, `usage` or `io`. `session_snapshot` also returns
  the PNG as an image. `session_events` waits at most 30 s.

Register it with Claude Code:

```console
$ claude mcp add isoline -- isoline mcp
```

or with Claude Desktop, in `claude_desktop_config.json` (Settings → Developer → Edit
Config), giving the full path to `isoline` if it is not on `PATH`:

```json
{
  "mcpServers": {
    "isoline": { "command": "isoline", "args": ["mcp"] }
  }
}
```

Claude Desktop does not start it in a project folder, so give it absolute paths.
There is no network transport.

## Editor

`isoline edit FILE` (or `isoline-editor FILE`) opens the editor. It has a node canvas
on the left, a live preview with tiling and channel views, params with sliders (one
per component of a vector param, a colour picker for a `color` param), and
diagnostics. A code pane with inline diagnostics opens with `e`. The canvas, params
and code pane are three views of one `.isoline` file. Every canvas action (moving a
node, wiring a port, scrubbing a value, renaming) is one text edit and one undo step,
so it shows up in git like a hand edit. A typo doesn't freeze the canvas: a
statement that doesn't parse shows as a red error node with its text and error
(move it, delete it, or double-click it to fix it), and every other node can still
be moved, deleted, renamed and edited. Sliders, colour pickers and node widgets
wait for the fix, and the preview and thumbnails keep their last good bake.

Every node shows all of its inputs and outputs. A `let` whose value is one call,
such as `let height = mix(cells, 1.0, add)` or `x |> smoothstep(0.0, 0.6)`, has a
row per parameter of the function (`a`, `b`, `t`): a wire, a value you can scrub or
pick (enums are dropdowns), the parameter's default (dimmed; editing it writes
`freq=8`, setting it back removes it), or a read-only chip for an expression
argument. Any other `let` is an `expression` node with a row per name it reads.

![The node canvas: bricks_blocks.isoline with the mask block selected and its thumbnail](docs/img/editor-canvas.png)

| Action | |
|---|---|
| right-drag or middle-drag · wheel · `f` | pan · zoom around the cursor · fit everything |
| click · Shift+click | select · toggle in selection |
| drag empty canvas · Shift+drag · Ctrl+drag | box-select · add to selection · remove from selection |
| drag a node | move it; writes `#[pos(x, y)]`, snapped to a 20-unit grid |
| drag an output port onto an input row | wire it (rewrites a block input's binding, that one call argument, or an expression's name; with type feedback) |
| drag from an input onto an output | wire it from the input end (a later source moves up above its user) |
| drag a wire off an input · onto empty canvas · onto another input · `Esc` | pick it up · unplug (a block input or argument reverts to its literal or default, an expression / `out` reference becomes a literal) · move it there · cancel |
| click a wire, then `Del` / `Backspace` · right-click a wire or a connected input | remove it · "disconnect" (dashed wires come from params and `uv`) |
| drag / click a value, click a swatch or a dropdown | scrub / type a literal input or argument in place, or pick an enum argument; every colour literal (gradient stops too) and every colour call with literal arguments (`rgb8(255, 136, 0)`, `hsv(0.1, 0.8, 0.9)`, …) has a swatch on its node, in the params pane, in the code pane and in the node editor; the picker offers the file's colours and writes a call back in its own form |
| while typing a value: `Enter` · `Esc` · `Tab` / `Shift+Tab` · `↑` / `↓` | set it (an invalid value shows in red and is not set) · cancel · set it and type the next / previous value · nudge one step (Shift ×0.1, Ctrl ×10) |
| `Tab` or double-click empty canvas, `+` on a port | add a node, param, out or expression (`add`, `multiply`, `mix`, …) from a searchable list (↑ / ↓ or hover picks, `Enter` adds) |
| drag an output's wire onto empty canvas | add a node there, wired from the output: the list shows only nodes with an input that takes it (`Esc` cancels) |
| type a formula in the add-node list: `(_ + 7) / 4`, `fbm(_, 5, 7)`, `*3+2` | add it as a `let` (`let expr = (add + 7) / 4`, `let fbm2 = fbm(add, 5, 7)`): `_` is the output the list was opened from, a leading operator puts it first, and on empty canvas `_` is a placeholder of the right type, selected in the node editor; the top entry shows the type (`→ float`) or the error, and `Enter` adds it only once it compiles |
| double-click a node, or `Enter` | edit its block body (or a `let` / `param` / `out` statement) on the node |
| `F2` · `Ctrl+D` · `Del` | rename · duplicate · delete |
| `Ctrl+C` · `Ctrl+X` · `Ctrl+V` on the canvas (or the node / canvas menu) | copy · cut the selected nodes to the clipboard as isoline text · paste it under the mouse, keeping the layout: names the file has get fresh ones (the pasted nodes stay wired to each other), names it lacks are unwired; one undo step |
| `p`, or right-click empty canvas | show / hide every node's preview thumbnail (a view setting, remembered; hidden ones are not baked) |
| right-click a node | edit, show / hide preview (any block, `let`, `out` or vector / colour `param`), set colour… / edit doc (`#[color]`, `#[doc]`), collapse, promote to block / inline, materialise as pass / make plain let, … |
| hover a node, a port, a palette entry or a name in code | what it is: a builtin's signature and doc, a block's header, a param's type and range, a `#[doc]` |
| `u` / `Ctrl+Z` · `Ctrl+Shift+Z` / `Ctrl+Y` | undo · redo (one history for canvas, nodes and code) |
| `i` · `Esc` · `:` · `Ctrl+P` | edit text (INSERT) · back to NORMAL · command line · palette |
| `a` · `A` · `I` · `o` / `O` | INSERT after the cursor · at the line's end · at its first non-blank · on a new line below / above |
| ``Ctrl+` `` or `Ctrl+~` | toggle INSERT / NORMAL (from the canvas it opens the code pane; a node editor stays open) |
| `Ctrl+C` · `Ctrl+X` · `Ctrl+V` with nothing selected | copy · cut the whole line · paste a copied line above the cursor's line (as in VS Code) |
| `Ctrl+N` · `Ctrl+O` · `Ctrl+S` · `Ctrl+Shift+S` · `Ctrl+Q` | File menu: new · open · save · save as · exit (asks before dropping unsaved changes); Save As into another folder rebases relative image paths |
| another program changes the open file | the editor reloads it in place, keeping the view, selection, node editors and cursor, as one undo step ("external edit"); unsaved edits are merged with the disk's changes, and where both changed the same lines it asks: keep mine · take disk · show diff. A file deleted on disk keeps its buffer (marked in the title) and saving recreates it; saving over newer text on disk asks first |
| path row: name · `…` · right-click | type the path · choose the file (relative to a saved graph, absolute for an unsaved one or another drive) · make relative / absolute |
| drop `png` / `exr` files | on the canvas: new `image` nodes where they fall; on a path row: replace its file |
| `Ctrl+Shift+O` · `:path` · `:paths` | in the code pane, choose the file of the path string under the cursor · convert that string · convert every path (also File → Make paths relative / absolute) |
| `Ctrl+Shift+E` · `:export` | File → Export…: pick a folder, size, outputs, PNG / EXR and bit depth per output, and backend; bakes through `isoline build`'s code, so the files are the same bytes. "Remember settings" writes them as a `[[target]]` in `isoline.toml`, so `isoline build` reproduces the export |
| hover the bake time · `:gpu-reset` | where the preview bake's time went (pipelines and their cache, upload, GPU, readback, passes, thumbnails), the adapter and backend (a software adapter is flagged), cached pipelines and GPU health · drop the preview's GPU device and open a new one, as a relaunch would (also offered when 3 bakes in a row of one structure take over 3 s; a lost device is reset by the next bake) |
| `Tab` · `Enter` / `Space` in a dialog or menu | focus a button · press the focused one (`Enter` with none focused saves) |
| drag a pane border | resize the code, preview, params and diagnostics panes (remembered across runs) |

**Passes.** A `pass` node has a muted blue stripe and its grid as subtitle (`pass 512²
clamp`, `pass auto wrap`); a node that calls a multi-pass builtin (`blur`,
`distance_transform`, …) has a `▦` mark, and its tooltip says at what size. The
node menu's "materialise as pass" turns a `let` into a `pass` (and "make plain let"
back), as one undo step; the add-node list has "pass" too. The preview keeps the
results of passes in memory (up to 512 MiB per backend, least recently used first
out), so an edit re-runs only the passes it reaches: dragging a colour after a blur
does not re-run the blur. While a long chain of passes bakes, the status line shows
`pass 3/7 · NAME` with a `✕`; an edit, the `✕` or `:cancel` stops it between passes
and the preview keeps its last image. Thumbnails show values that read passes too.

Press `?` inside the editor for every key and mouse action.

New files start from a small block graph, and so does `isoline init`.

## Editor integrations

`isoline lsp` is a language server (LSP, on stdin/stdout). Any editor with an LSP
client gets what the code pane has:

- diagnostics as you type
- completion and signature help
- hover docs
- go to definition and find references
- rename
- formatting (`isoline fmt`)
- colour swatches with a picker: a colour call such as `rgb8(255, 136, 0)` is written
  back in its own form
- the outline

[`editors/vscode`](editors/vscode) is a minimal VS Code extension. It has syntax
highlighting and starts `isoline lsp`. It isn't published: build it with
`npm install && npm run compile` and run it from that folder (see its
[README](editors/vscode/README.md), which also shows a Neovim setup).

## Building

Rust 1.95 or newer. `cargo build --release` produces `isoline` and `isoline-editor`;
`cargo test --workspace` runs everything, including golden-image and CPU/GPU
cross-check tests (skipped when no GPU adapter is available). See
[`CONTRIBUTING.md`](CONTRIBUTING.md).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.
