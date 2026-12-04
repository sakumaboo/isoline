# Using the editor

`isoline edit FILE` (or `isoline-editor FILE`) opens the editor. It shows one
`.isoline` file three ways: as a node canvas, as params with sliders, and as text in
the code pane. They are views of the same text. Every canvas action (moving a node,
wiring a port, scrubbing a value, renaming) is one text edit and one undo step, so
it shows up in git like a hand edit.

Press `?` in the editor for every key and mouse action; [Editor keys](../reference/editor-keys.md)
has the same list.

![The node canvas: bricks_blocks.isoline with the mask block selected and its thumbnail](../img/editor-canvas.png)

## The window

- **The canvas** fills the left of the window.
- **The code pane** docks under the canvas. It starts closed: `e` (or `Ctrl+E` in any
  mode) shows and hides it, and `i`, `Enter` or a click on a diagnostic opens it for
  typing.
- **The preview**, top right, shows one output at a time (`1`–`9` or click a tab),
  tiled 1×1, 2×2 or 3×3 (`t`), in one channel or all (`c`).
- **The params pane** has a slider per param: one row per component of a vector
  param, a colour swatch for a `color` param.
- **The diagnostics pane** lists errors and warnings; click one to jump to it. Below
  them it shows the log of the last bake (`F5`), export or GPU reset, until the next
  edit.
- **The status line** shows the mode, the file, the error and warning count, the
  last bake's backend and time, the preview size and the cursor.

Drag a pane border to resize the panes; the sizes are remembered across runs. New
files start from a small block graph, as `isoline init` does.

The panes look like a terminal (box-drawing borders, a `:` command line, a `Ctrl+P`
command palette); the canvas looks like a modern node editor.

## Nodes

The canvas has one node per `param`, `let`, `out`, `pass` and `block`. A coloured
stripe on each node's left edge shows its kind: amber for a param, green for an out,
blue for a pass, grey for `uv`, and light grey for lets and blocks. A subtitle under
the node says what it is (`fbm`, `expression`, `param int`, `out vec3`, `pass 512²
wrap`). A `fn` is not a node.

Every node shows all of its inputs and outputs:

- **A block** has a row per input and per output, from its header.
- **A call node** is a `let` whose value is one call, such as
  `let height = mix(cells, 1.0, add)` or `x |> smoothstep(0.0, 0.6)`. It has a row per
  parameter of the function (`a`, `b`, `t`), optional ones included. A row shows its
  argument: a wire, a value you can scrub or pick (enums are dropdowns), the
  parameter's default (dimmed; editing it writes `freq=8`, setting it back removes
  it), or a read-only chip for an expression argument. A shape (or field) input a
  new node leaves unwired is an empty port with a muted `shape` (`field`) hint; the
  text holds a placeholder circle (`as_sdf(length(uv - 0.5) - 0.25)`, or
  `length(uv - 0.5)`) so it compiles, and wiring the input replaces it.
- **An expression node** is any other `let` (operators, nested calls, a chain of
  pipes). It has a row per use of a name in its value and a row per literal operand
  of its operators, all in source order, left to right. A value row is labelled by
  its place (`#1` first, `#2` second, …), which no name can be, so it never looks
  like an input it reads. In `let expr = 1 - outline_1`, the rows are `#1 = 1` and
  `outline_1`; in `let b = a - 0.4`, `a` and `#2 = 0.4`; in `x * x`, two `x` rows,
  each wired and unwired on its own. Wiring, unwiring or editing a row leaves the others in place. Literals inside
  a call stay hidden. A number's row includes a unary minus written on it, and edits
  keep the operator as written: dragging the `0.4` of `a - 0.4` past zero writes
  `a - -0.1`, never `a + 0.1`, so the row always shows the value in effect.
- **`param`, `out` and `uv` nodes** are compact: at most one input and one output.

Wires are coloured by type. Wires from params and from `uv` are dashed and dimmer:
they carry a constant or the coordinate, not an image.

### Help on hover

Hover a node, a port, a palette entry or a name in the code pane to see what it is: a
builtin's signature and doc, a block's header, a param's type and range, a `let`'s
type and expression, and any `#[doc]`. A port's tooltip shows its type and what
feeds it.

## Move, select and view

- Pan with the right or middle mouse button; zoom with the wheel or a pinch. `f` fits
  every node in view.
- Click a node to select it and move the code cursor to its statement. `Shift+click`
  toggles a node. Drag on empty canvas to box-select (`Shift+drag` adds,
  `Ctrl+drag` removes). `Ctrl+A` selects every node; the selection then moves,
  deletes, duplicates and copies like any other. When the code pane, a node editor
  or a text field has the keyboard, `Ctrl+A` selects its text instead.
- What a node's outline means:

  | Look | Meaning |
  |---|---|
  | thick amber border, amber name | selected |
  | dashed light-grey ring just outside | the node under the code cursor; its wires are drawn light too |
  | both | selected and under the code cursor (a click does both) |
  | thin amber border | under the pointer |
  | red border and stripe, red dot | has errors (inside the amber border when selected) |
  | purple ring further out, with a caption | marked by an external program |

- Drag a node (or the selection) to move it. It snaps to a 20-unit grid, and its
  position is written as `#[pos(x, y)]`. Nodes without `#[pos]` are laid out
  automatically, in columns by dependency, until you move them.

## Add nodes

- `Tab`, or a double-click on empty canvas, opens the add-node list at the cursor:
  builtins by category, "empty block", the file's `fn`s, params of each type, an
  `out`, and expressions (`add`, `subtract`, `multiply`, `divide`, `mod`, `negate`,
  `min`, `max`, `mix`), `uv` and `texel` under **input**, and `pi` and `tau` under
  **constant**. Type to filter, `↑` / `↓` or hover to pick, `Enter` to add. An
  operator symbol finds its operator: `+` lists `add`, `-` lists `subtract` then
  `negate`, and `*`, `/` and `%` list `multiply`, `divide` and `mod`.
- The `+` on a hovered output port opens the list from that port: it shows only nodes
  with an input that takes the port's type, and wires the new node from it.
  The wire goes into the first input that takes the type as it is; when only an
  input that converts it fits (a float into `vec2 p`), the status line says so.
- Dropping an output's wire on empty canvas opens the same list there.
- A new node writes only its required inputs (`fbm(uv)`), so the others show as dimmed
  defaults. A centred shape whose `p` is `uv` also writes `center=vec2(0.5, 0.5)`, so
  the whole shape shows in the middle of the texture; wired into other coordinates,
  it keeps its origin. It is named after the entry, with `_1`, `_2`, … when that name
  is taken.
  A builtin's name always counts as taken, so the `let` does not hide the function it
  calls: the first `invert` node is `invert_1`.
- A `+` on an unwired `vec2` input offers `uv` and `texel`.
- New params are inserted after the last param, with a fresh name and a range (for
  example `param amount: float = 0.5 in 0.0..1.0`); the rename editor opens on them.
  The empty-canvas right-click menu has the same entries.

### Quick expressions

Type a formula into the add-node list to add it as a `let`:

- `_` stands for the output the list was opened from. From `add`, `(_ + 7) / 4` adds
  `let expr = (add + 7) / 4`, and `_ * _` squares it.
- A formula that starts with an operator gets `_` in front: `*3+2` from `add` adds
  `let expr = add * 3 + 2`. To negate the source, write `-_`.
- A call works too: `fbm(_, 5, 7)` from `add` adds `let fbm_1 = fbm(add, 5, 7)`, a call
  node with its `p` wired; `_ |> fbm(5, 7)` adds the same call as a pipe.
- On empty canvas `_` becomes a placeholder of the type its position needs
  (`fbm(_, 5, 7)` gives `fbm(vec2(0.0, 0.0), 5, 7)`), selected in the node editor so
  you can type over it.
- The top entry shows the result type (`→ float`) or the error, and `Enter` adds the
  formula only once it compiles.

`_` exists only in this list; the language never sees it.

## Wire

- Drag an output port onto an input row to wire it: anywhere on the row (its name,
  value or port dot) counts. This rewrites a block input's binding, that one call
  argument, or every use of an expression row's name. Dropped on an expression
  node's header, the wire replaces its source input instead. While
  you drag, inputs that can take the wire are ringed and the others dimmed, with the
  reason as a tooltip.
- You can also drag from an unwired input onto an output.
- If the source is defined below its new user, the editor moves its definition (and
  what it reads) up, so the file stays define-before-use. It refuses only a wire
  that would make a cycle.
- **Unplug** a wire by dragging it off an input onto empty canvas, by selecting it
  and pressing `Del`, by `Alt+click`ing it, or with "disconnect" in a right-click
  menu. While `Alt` is held, the wire under the cursor turns red; the click
  disconnects it in one undo step, as `Del` does. A block input or a
  call argument reverts to the literal it had before you wired it in this session,
  else to its default; an expression or `out` reference becomes a literal (a param's
  value, or zero of the right type). Drop a picked-up wire on another input to move
  it. `Esc` cancels a drag.
- Dropping a wire on the body of an expression node or an `out` replaces its *source
  input*: the first operand, followed down from its value.
- "bypass X" in a node's menu replaces every use of `X` in it with X's own source
  input.

## Edit values

- **Drag** a number to scrub it (`Shift` for finer steps). A whole drag is one undo
  step.
- **Click** a number to type it. `Enter` sets it, `Esc` cancels, `Tab` / `Shift+Tab`
  set it and move to the next or previous value, `↑` / `↓` nudge it (`Shift` ×0.1,
  `Ctrl` ×10). An invalid value turns red and is not set: an `int` takes a whole
  number, a `float` any finite number, a colour a hex literal, a `vec2` `vec2(x, y)`
  or `x, y`. The params pane works the same way.
- **Constants.** A `float` also takes `pi` and `tau` and arithmetic on them: `-pi`,
  `tau / 4`, `(pi + 1) * 0.5`. The text keeps the expression (formatted: `tau/4` is
  written `tau / 4`), and the field shows its value, `1.5708`; hover it to see the
  expression. Scrubbing or nudging writes the number in its place. A bare `pi` is a
  wire from a `pi` node (see below). In the params pane, the value is used.
- **Enum arguments** (`basis=perlin`) are dropdowns.
- **Colours.** Every colour literal and every colour call with literal arguments
  (`rgb8(255, 136, 0)`, `hsv(0.1, 0.8, 0.9)`, `hex("#f80")`) has a swatch: on its node
  (in a strip along the bottom), in the params pane, and before it in the code pane
  and the node editor. Clicking it opens a picker with a saturation and value square,
  a hue bar, an alpha bar when the colour has alpha, hex and 0–255 fields, and the
  colours already in the file. The pick is written back in the same form: `#F80`
  keeps its case and length while the colour fits it, `rgb8(…)` stays `rgb8(…)` with
  integers, `hsv` keeps its hue on grey. A colour call with a wired argument varies
  per pixel and has no picker.
- **Vector params** have one slider per component. Moving one rewrites only that
  argument of `vecN(…)`, so `vec2(gap, 0.0)` keeps its reference to `gap`.
- A params pane type tag with a `◆` marks a *structural* param: changing it rebuilds
  the GPU pipeline, so its slider is slower. Other params only update a value on the
  GPU, as most literals do ([The preview](#the-preview)).

## Edit code on a node

Double-click a node, or press `Enter` on the one selected node, to edit it in place:
a block's body, or a `let`, `param` or `out`'s whole statement. "edit" in the node's
menu opens the whole statement, header included. A burst of typing is one undo step,
and the code pane follows along. `Esc` or a click outside closes the node editor;
switching windows keeps it open.

## Node operations

From the keyboard or a node's right-click menu:

- **Rename** (`F2`): updates every reference. `F2` in the code pane renames the name
  under the code cursor the same way.
- **Duplicate** (`Ctrl+D`) and **delete** (`Del`) act on the selection. Deleting a
  node resets the inputs wired to it.
- **Copy, cut, paste** (`Ctrl+C`, `Ctrl+X`, `Ctrl+V` on the canvas): the selection goes
  to the clipboard as plain isoline text, with its attributes and the `fn`s it calls.
  Paste puts it under the mouse, keeping the layout. Names the file already has get
  fresh ones (`a` → `a2`) and the pasted nodes stay wired to each other; references
  to names the file lacks are unwired (the status line names them). The paste goes
  after the last statement it uses, and becomes the selection.
- **Collapse** a node to its header (`#[collapsed]`).
- **Show / hide preview** (`#[preview]`) on a block, `let`, `out`, vector param or
  colour param: a live thumbnail under the node. `p` hides or shows every thumbnail
  at once (a view setting; hidden thumbnails are not baked).
- **Set colour…**, **clear colour** and **edit doc** write `#[color(#hex)]`, which
  tints the node, and `#[doc("…")]`, which ends its tooltip.
- **Promote to block** wraps a `let` in a block whose inputs are the names it reads;
  **inline** does the reverse for a one-expression block. Both are refused unless the
  compiled program stays the same.
- **Materialise as pass** turns a `let` into a `pass`; **make plain let** turns it
  back ([Passes](passes.md)).
- **Go to definition**, and on a node that calls a `fn`, "go to fn".

Every operation is one undo step. `u` or `Ctrl+Z` undoes, `Ctrl+Shift+Z` or `Ctrl+Y`
redoes. One history covers the canvas, the params, node editors and the code pane;
it keeps 200 steps and is cleared when you open another file. Typing is grouped into
one step until you pause for a second, move the cursor, or switch between typing and
deleting.

## The `uv` nodes

`uv` is the coordinate of the pixel being computed. Where a reader's `uv` node sits is
stored on the reader as `#[uv(dx, dy)]`, measured from the reader's corner. A node
that reads `uv` without that attribute gets a small `uv` node of its own, just left
of it. The same goes for `texel`.

- **Shared nodes.** Readers whose `uv` nodes land on the same spot share one node,
  with a wire to each. A node you add from a `uv` node's output (its `+`, or a wire
  dropped on empty canvas) shares that node. So does a node you wire it into, and a
  node you duplicate without its `uv` node. Two readers whose `uv` nodes only meet by
  chance are merged the same way: from then on they move and delete together.
- **Moving.** A `uv` node moves only when it is selected. Dragging a reader leaves
  its `uv` node where it is. Dragging a shared node moves it for all of its readers.
  When you place a `uv` node, its reader is pinned with `#[pos]` if it isn't already,
  so auto-layout never carries the `uv` node away.
- **Deleting.** Deleting a `uv` node disconnects it from every reader it feeds. An
  argument whose default is `uv` (such as `fbm`'s `p`) goes back to its default.
- **Adding.** Pick `uv` or `texel` under **input** in the add-node list. The new node
  is kept only once you wire it.

### Constant nodes

`pi` (π = 3.14159…) and `tau` (τ = 2π = 6.28318…) are nodes in the same way, under
**constant** in the add-node list, and show their value under them. Wire one into a
`float` input: the text reads `rotate(uv, pi)`, and the node is stored on the reader
as `#[pi(dx, dy)]`. They are shared, moved and deleted like `uv` nodes. Deleting
one gives the input a `0.0`. A node that reads `pi` inside an expression
(`sin(uv.x * tau)`) gets a `tau` node wired into it, below its `uv` node. A
constant expression given as a value (`tau / 4`) is a value field, not a node, and a
param's value is never wired.

## The code pane

The code pane is a full text editor with syntax colours, inline diagnostics and
colour swatches. Every edit is compiled after a short pause, and the preview is baked
again on a worker thread.

- **Modes.** INSERT while you type; `Esc` goes back to NORMAL. In NORMAL, `i` or
  `Enter` edit, `a` after the cursor, `A` at the end of the line, `I` at its first
  non-blank, `o` / `O` on a new line below / above. ``Ctrl+` `` (or `Ctrl+~`)
  toggles the code pane like a terminal: it opens the pane in INSERT, and pressed
  again it leaves INSERT and closes the pane. In a node editor it only pauses the
  editor, which stays open. `Esc` leaves INSERT without closing anything.
- **Completion.** In INSERT, typing a name opens a list of what may go there: builtins;
  the params, lets, blocks and block outputs defined above; inside a block body only
  its inputs, its lets and builtins; keywords at the start of a statement; attribute
  names after `#[`; a block's outputs after `name.`; and in a call, the argument names
  not given yet. `Ctrl+Space` opens it on demand; `Tab` or `Enter` accepts. Accepting
  a builtin writes its call with the required arguments as placeholders. Inside a
  call, a hint above the cursor shows the parameters, with the current one
  highlighted.
- **Go to definition**: `gd` in NORMAL.
- **Rename** (`F2`, in INSERT or NORMAL): with the cursor on a `param`, `let`, `block`,
  `out` or `fn` name, at its definition or at any use, a small field opens over the
  name with it selected. `Enter` renames it and every reference as one undo step;
  `Esc` cancels. It is the same rename as the canvas's `F2` and the language server's,
  so keywords, builtin names and names already in use are refused with the reason.
  In NORMAL with nodes selected on the canvas, `F2` renames the selected node instead.
- **Line clipboard.** In INSERT with nothing selected, `Ctrl+C` copies the whole line
  and `Ctrl+X` cuts it; `Ctrl+V` of that text pastes it above the cursor's line, as
  in VS Code.
- **Commands** (`:`): `:w`, `:e FILE`, `:q`, `:wq`, `:x`, `:q!`, `:e!`, `:bake [N]`,
  `:export`, `:size N|WxH|W:H`, `:backend cpu|gpu|auto`, `:tile N`, `:fmt`, `:cancel`,
  `:gpu-reset`, `:path …`, `:paths …`, `:help`. `Ctrl+P` opens the command palette.

Saving (`Ctrl+S`) and `:fmt` format the file with `isoline fmt` (save skips this while
the file has syntax errors).

## While the file has errors

A typo doesn't freeze the canvas. Every statement that parses is still a node, and a
statement that doesn't parse is a red **error node** showing its text and its error.
You can move or delete the error node, or double-click it to fix it. Other nodes can
still be moved, deleted, renamed and edited in the node editor. Wiring, adding nodes,
sliders, inline widgets and pickers on the canvas wait until the error is fixed;
swatches in the code pane still work. The preview, thumbnails and params keep their
last good state. If the parser cannot recover the file's structure (an unclosed
`{`), the canvas keeps the last good graph, read-only, and the status line says so.

## Files

The File menu (and the keys in [Editor keys](../reference/editor-keys.md#file)) has
New, Open, Save, Save As, Export and Exit. Each asks before dropping unsaved changes.

### When the file changes on disk

Another program (an agent, a second editor, `git checkout`) may rewrite the open
file. The editor notices within a second:

- **No unsaved edits**: it reloads the file in place as one undo step, "external
  edit", keeping the view, the selection, the cursor and open node editors.
- **Unsaved edits**: it merges the disk's changes into yours, line by line. Where
  both changed the same lines, it asks: **keep mine**, **take disk** or **show
  diff**. Nothing is lost silently.
- **Deleted on disk**: the buffer is kept and the title says `[deleted on disk]`;
  saving recreates the file.
- **Saving over newer text** asks **overwrite**, **merge** or **cancel**.

### Images and file paths

Drop PNG or EXR files on the canvas to add `let NAME = image("…")` nodes where they
fall, named after the files. A path argument's row shows the file name (red, with
the error on hover, when the file can't be read) and a **…** button that opens a file
dialog. A picked file is written relative to a saved graph's folder (absolute on
another drive, or for an unsaved graph). Click the name to type a path; right-click
the row to make it relative or absolute. File → Make paths relative / absolute, or
`:paths relative|absolute`, rewrites every path; `Ctrl+Shift+O` or `:path …` works
on the path string under the code cursor. Save As into another folder rewrites
relative paths so they still name the same files. When an image file changes, the
preview reloads it.

### Bake and export

- **Export settings on outputs** (#152, #215). Each `out` node has an eye and a
  size in its header, and so does each preview tab.
  - The eye says whether the output is exported. Clicking it writes
    `#[export(false)]` (preview-only: shown in the editor, skipped by F5, Export
    and `isoline build`) or removes it. A preview-only output's tab and name are
    dimmed.
  - The size is the output's own (`512²`, `2048×1024`), or `auto` for the bake
    size. Clicking it on the node (or **export size…** in the node's menu) opens a
    small editor: `auto`, the presets 256 to 4096, or a typed `N` or `WxH` with
    Enter. It writes `#[size(W, H)]`.

  The node menu also has **make preview-only** / **export**. See
  [Per-output export](tiling-and-outputs.md#per-output-export-preview-only-outputs-and-sizes).
- `F5` or `:bake [N]` bakes every output to disk through the same code as
  `isoline build GRAPH`, so the files are the same bytes. It uses the nearest
  `isoline.toml` above the graph: a graph with a target there is baked as that
  target (its folder, size, params and file names), and `:bake N` overrides the
  size. It bakes the saved file, so save first. Preview-only outputs are skipped,
  and outputs with a size of their own keep it.
- `Ctrl+Shift+E`, File → Export… or `:export` opens the export dialog: a folder
  (empty means the graph's folder), the size, the **scale** (×¼, ×½, ×1, ×2, ×4 or a
  typed factor such as `3` or `1/3`, applied to every output's size), the backend,
  and per output a checkbox, PNG or EXR, the bit depth, its own size (empty for the
  dialog's size), the size it is written at after the scale, and the file name.
  The checkboxes and sizes start from the graph's `#[export]` and `#[size]`, or
  from the target in `isoline.toml` where it overrides them. The size is a width and a
  height: the presets 256 to 4096 set the longer side, the aspect presets (1:1, 2:1,
  1:2, 4:3, 3:4, 16:9, 9:16) keep the longer side, and with **lock** on, typing one
  side sets the other at the locked aspect. Typing `WxH` in either field sets both.
  The dialog shows what the size comes to, such as `2048 × 1024 · 2:1 · 2.1 MP`. A
  non-square size is remembered as `size = "2048x1024"`.
  Unsaved changes are saved first. **Remember settings** writes the choices as the
  graph's `[[target]]` in the nearest `isoline.toml` (or a new one next to the
  graph), so `isoline build` reproduces the export. An existing target is updated in
  place, keeping its layout and comments, and the dialog starts from it next time.
  Only what differs from the file's `[defaults]` is written into the target, and
  `only` and an output's `size` only where they differ from the graph. The scale
  is not remembered.

## The preview

- The preview bakes on the GPU when one is available and on the CPU otherwise
  (`:backend cpu|gpu|auto`).
- **Size and aspect.** `:size N` previews at N², `:size 512x256` at 512×256, and
  `:size 2:1` at 2:1 keeping the preview's longer side (512² becomes 512×256). A
  non-square preview is letterboxed in the pane, never stretched, and the node
  thumbnails take its aspect. A graph whose target in `isoline.toml` has a
  non-square `size` opens with the preview at that aspect. The status bar and the
  pane's title show the size (`512²`, `512×256`). What a non-square size does to
  `uv`, `texel` and tiling: [Non-square outputs](tiling-and-outputs.md#non-square-outputs).
- **Which edits recompile the GPU shader.** A number or colour written in the graph
  (a block input's value, a call argument, `smoothstep`'s edges, a gradient's stops
  and colours, a `hex("…")`) and a param without `◆` are *uniforms* on the GPU:
  changing one, by slider, scrub, typing, `graph set` or `graph set-code`, only
  rewrites a value, and the preview follows in milliseconds. These edits compile a
  new shader:
  - a value a builtin needs while it builds the shader: `octaves`, `lacunarity`,
    `gain`, a `seed`, the corners of `ngon` and `star`, a frequency while `tile` is on
    (it is rounded to a period), a pass's `res`, erosion `steps`, and a `◆` param;
  - anything that changes the graph's shape: a new node, wire or expression, an enum
    such as `basis`, an argument written for the first time (over its default) or
    removed, a colour's alpha moved away from 1;
  - more than 4088 values in one graph: the ones past that are compiled in.

  A shader seen before this session comes from the cache at once.
- **While a shader compiles**, the preview keeps the last image and says
  `compiling… 2.4 s` over it and in the status line; the editor stays responsive. A
  newer edit does not queue behind the compile: one that needs no new shader bakes at
  once, and one that does waits for the compile in flight (a driver compile cannot be
  stopped), then compiles next. Edits in between are skipped. The live session's
  `state` has `compiling` meanwhile.
- Hover the bake time in the status line to see where the time went: pipelines and
  their cache, upload, GPU work, readback, passes and thumbnails, and the GPU adapter
  (a software adapter is flagged) and its health.
- A bake that spent its time compiling shaders (at least 1 s, and four times its GPU
  time) says so in the status line and the tooltip: `shader compile took 19.2 s`. A
  new program compiles once, and a GPU reset does not help. A heavy input read at
  many offsets makes a large shader: `normal_from_height`, `curvature` and
  `ao_from_height` make such an input a pass themselves
  ([Passes](passes.md#multi-tap-builtins)), and warning W0010 points out where they
  cannot.
- If bakes turn slow (three GPU bakes in a row over 3 s each, shader compiles
  included), the status line says so and gives the tooltip's advice. When the time
  went into compiling shaders, it says how long the compile took and suggests making
  the heavy input a `pass`; a GPU reset would not help. Otherwise it offers to reset
  the GPU. `:gpu-reset` does it on request: it opens a new GPU device, as a relaunch
  would. A lost device is reset by the next bake.
- A graph with no `out` has nothing to preview: the preview says ``no outputs: add
  `out NAME = …` ``.

### Passes in the editor

A `pass` node has a blue stripe and its grid as subtitle (`pass 512² clamp`,
`pass auto wrap`). A node that calls a multi-pass builtin (`blur`,
`distance_transform`, the erosion builtins) has a badge right of its name, two
stacked blue squares: a layer computed on a grid. Hover it to see the builtins and
the grid they run on (`materialised as a pass at 128², wrap`, or the bake size or
512² outside a `pass`).

The preview keeps the results of passes in memory (up to 512 MiB per backend, least
recently used first out), so an edit re-runs only the passes it reaches: dragging a
colour after a blur does not run the blur again. While a long chain of passes bakes,
the status line shows `pass 3/7 · NAME` with a `✕`. An edit, the `✕` or `:cancel`
stops it between passes, and the preview keeps its last image. Thumbnails reuse the
preview's passes.

## External programs

Scripts and agents can see what you see in the editor, point at nodes and make
edits while you work. The status line shows `external: edits`; click it to switch
between **allow edits**, **read-only** and **off**. See
[Scripts and agents](agents.md#drive-the-running-editor).
