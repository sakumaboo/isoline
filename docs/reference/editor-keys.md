# Editor keys

<!-- Generated from the editor's `?` help (`HELP` in crates/isoline-editor/src/app.rs);
     do not edit by hand. A test fails when this file is out of date: regenerate it with
     `ISOLINE_BLESS=1 cargo test -p isoline-editor editor_keys_doc`. -->

Every key and mouse action in the editor, as `?` shows them inside it.
[Using the editor](../guides/editor.md) explains them in context. NORMAL and
INSERT are the code pane's modes: INSERT while you type, NORMAL otherwise.

## canvas

| Keys | Action |
|---|---|
| right-drag / middle-drag | pan |
| wheel / pinch | zoom around the cursor |
| `f` | fit all nodes in view (also right-click on empty canvas) |
| click | select a node and jump to its statement; on empty canvas, clear |
| Shift+click | add / remove a node from the selection |
| `Ctrl+A` | select every node (the code pane, a node editor or a text field with the keyboard keeps its own select-all) |
| hover | help: a node, port, builtin, palette entry or a name in code shows what it is |
| drag empty | box-select nodes (Shift+drag adds, Ctrl+drag removes) |
| drag node | move it (or the selection); writes #[pos], snapped to 20 |
| `Tab` / dbl-click empty | add a node, a param, an out or an expression (add, multiply, mix, …) at the cursor |
| right-click empty | menu: fit view, show / hide all previews, add a param (int, float, vec2/3/4, color) or an out |
| `p` | show / hide every node's preview thumbnail (a view setting, remembered; hidden ones are not baked) |
| click + on a port | add a node or an out wired from that output (hover the port); on a vec2 input, a uv or texel node of its own wired into it |
| click pi or tau in the list | under constant: a node of its own showing its value, kept once wired into a float input (saved on that node as #[pi(dx, dy)]); otherwise as a uv node, below |
| click uv or texel in the list | under input: a node of its own, kept once wired (saved on that node as #[uv(dx, dy)]); unwired, it is not saved. A uv / texel node moves only when selected, not with the nodes it feeds; nodes added or wired from it share it. Del on it disconnects every node it feeds (an argument whose default is uv goes back to its default) |
| `↑` / `↓` / `Enter` / `Esc` | in the add-node list: type to filter, pick (or hover), insert, close; an operator symbol, + - * / or %, lists its operator first (add, subtract then negate, multiply, divide, mod); or type an expression, (_ + 7) / 4, fbm(_, 5, 7) or *3+2, where _ is the port's output (or a placeholder) and a leading operator puts it first; Enter adds it once it compiles |

## nodes

| Keys | Action |
|---|---|
| dbl-click node / `Enter` | edit a block's body, or a let / param / out's whole statement |
| `Enter` / `Esc` | in a node editor: Enter closes a one-line one; Esc or a click outside closes (alt-tab keeps it) |
| `F2` | rename the selected node (updates every reference) |
| `Ctrl+D` | duplicate the selected nodes |
| `Ctrl+C` / `Ctrl+X` | on the canvas: copy / cut the selected nodes to the clipboard as isoline text (attributes, uv nodes and called fns included) |
| `Ctrl+V` | on the canvas: paste isoline text under the mouse, layout kept; clashing names get fresh ones, names the file lacks are unwired |
| click path row | click the name to type the path; … opens the file dialog; right-click: make relative / absolute; drop a file on it to replace |
| drag files in | png / exr files dropped on the canvas become image nodes where they fall |
| `Del` | delete the selected nodes (inputs wired to them reset) |
| right-click node | menu: go to definition, edit (the whole statement), show / hide preview (blocks, lets, outs, vector and colour params), rename, set colour… / clear colour, edit doc, duplicate, delete, collapse, promote / inline, materialise as pass / make plain let (a `pass` node has a blue stripe and its grid as subtitle; a stacked-squares badge marks a node calling blur, distance_transform, …), bypass |
| dbl-click red error node | a statement that doesn't parse: fix it in its editor; it can be moved or deleted (references reset); other nodes can be moved, renamed, deleted and edited, widgets and pickers wait for the fix |

## wiring

| Keys | Action |
|---|---|
| drag port to input | wire an output into an input row: a block input's binding, one call argument, or an expression's name |
| drag port to node | connect an output as an expression / out's source input |
| drag port to empty | add a node there, wired from the port: the palette lists the nodes that take it (Esc cancels) |
| drag input to port | wire from an input: drop it on an output (type feedback as from an output); a vec2 input dropped on empty canvas offers uv / texel |
| drag wired input to empty | unplug it: a block input or argument reverts to its literal or default, an expression / out reference to a literal |
| click a wire | select it (dashed wires come from params and uv) |
| `Del` / `Backspace` | remove the selected wire |
| Alt+click a wire | disconnect it in one step, as Del does a selected wire (with Alt held, the wire under the cursor turns red) |
| right-click a wire or input | menu: disconnect (and go to source, on a wire) |
| drag wired input to input | move the wire to another input row |
| `Esc` | while dragging a wire: cancel it |
| drag a value | scrub a literal input (Shift: finer); one undo step |
| click a value | type a literal input, text selected (Enter sets, Esc cancels; an invalid value shows in red and is not set); a float also takes pi, tau and arithmetic on them (tau / 4), kept as written and shown as its value; also in the params pane |
| `Tab` / `Shift+Tab` | while typing a value: set it and type the next / previous value of the node, then the next node |
| `↑` / `↓` | while typing a number: nudge it one step (Shift ×0.1, Ctrl ×10); each is one undo step |
| click a swatch | pick a colour: any colour literal or colour call (rgb8, hsv, …, written back in its own form), on its node, in the params or in code |
| click a dropdown | pick an enum argument (basis, mode, …) |
| click / drag a dimmed value | an omitted argument's default: typing or scrubbing writes it (freq=8); setting the default again removes it; Tab skips dropdowns |
| dbl-click a chip | an argument that is an expression: edit it in the node editor |

## code

| Keys | Action |
|---|---|
| `i` / `Enter` | edit text (INSERT); Enter on a selected node opens its editor |
| `Esc` | back to NORMAL |
| `gd` | go to the definition of the name under the cursor (a fn, param, let or block) |
| `F2` | rename the param, let, block, out or fn under the cursor (at its definition or any use) and every reference; Enter renames (one undo step), Esc cancels. In NORMAL with nodes selected, F2 renames the selected node |
| `Ctrl+Space` | in INSERT: list completions here (the list also opens as you type a name) |
| `↑` / `↓` / `Tab` / `Enter` / `Esc` | in the completion list: move, accept (a builtin writes its call with the required arguments), close it (INSERT stays) |
| `a` / `A` / `I` | INSERT after the cursor / at the end of the line / at its first non-blank |
| `o` / `O` | open a line below / above, with the same indent, in INSERT |
| `` Ctrl+` `` / `Ctrl+~` | toggle INSERT / NORMAL like a terminal: opens the code pane, and leaving INSERT closes it again; a node editor stays open, paused |
| `Ctrl+C` / `Ctrl+X` | in INSERT with nothing selected: copy / cut the whole line |
| `Ctrl+V` | after a line copy or cut: paste the line above the cursor's line |
| `Ctrl+Shift+O` | NORMAL, cursor in a path string: choose its file |
| `:path browse` / `:path relative` / `:path absolute` | the path string under the code cursor: choose its file, or rewrite it |
| `:paths relative` / `:paths absolute` | rewrite every path argument (also in the File menu); Save As rebases relative paths |
| `e` / `Ctrl+E` | show / hide the code pane |
| drag a pane border | resize the panes (remembered across runs); dbl-click resets |
| click a diagnostic | jump to it |

## history

| Keys | Action |
|---|---|
| `u` / `Ctrl+Z` | undo: params, wiring, moves, node edits, fmt and typing |
| `Ctrl+Shift+Z` / `Ctrl+Y` / `Ctrl+R` | redo (Ctrl+R in NORMAL only) |

## view

| Keys | Action |
|---|---|
| `1–9` / click a tab | select output |
| `t` | cycle tile view 1×1 / 2×2 / 3×3 |
| `c` | cycle channel rgb / r / g / b / a |
| `j` / `k` / `↑` / `↓` | select param (a row per vector component) |
| `h` / `l` / `←` / `→` | decrease / increase param |
| `H` / `L` / `Shift+←` / `Shift+→` | the same, ×10 |
| `gg` / `G` | first / last param |
| `Space` | force re-bake |
| `?` | this help |

## file

| Keys | Action |
|---|---|
| click File (top bar) | menu: New, Open…, Save, Save As…, Export…, Exit |
| `Ctrl+N` | new graph (asks to save, discard or cancel unsaved changes) |
| `Ctrl+O` | open a file (native dialog; asks first, as above). When another program changes the open file it reloads in place (one undo step, "external edit"), merges into unsaved edits, or asks keep mine / take disk / show diff where both changed the same lines |
| `Ctrl+S` / `:w [FILE]` | save (an untitled graph asks for a name; newer text on disk asks overwrite / merge / cancel first; a file deleted on disk is recreated) |
| `Ctrl+Shift+S` | save as (native dialog) |
| `Ctrl+Shift+E` / `:export` | export textures: folder, size, outputs, PNG / EXR and bit depth, backend; "remember settings" writes a target to isoline.toml (same path as `isoline build`) |
| `Enter` / `Esc` | in Export…: export (saving first) / cancel; a button Tab focused takes Enter instead |
| `Ctrl+Q` | exit (asks first, as above; so does closing the window) |
| `F5` / `:bake [N]` | bake every output to disk (same path as `isoline build`) |
| `:` | command line |
| `Ctrl+P` | command palette (↑ / ↓ or hover, Enter runs) |
| `Tab` / `Enter` / `Space` | in a dialog or menu: focus a button, then press it |
| `:e FILE` / `:e! FILE` | open (! discards changes) |
| `:q` / `:q!` / `:wq` / `:x` | quit |
| `:fmt` | format the graph (also done on save) |
| `:size N\|WxH\|W:H` | preview size: square, W×H, or an aspect at the longer side |
| `:backend cpu\|gpu\|auto` | preview backend (auto: GPU if available) |
| `:tile 1\|2\|3` | tile view |
| `:cancel` | stop a long preview bake between passes (or click ✕ by `pass 3/7` in the status line); the last image stays |
| `:gpu-reset` | drop the preview's GPU device and pipelines and open a new one (bakes turned slow, or the device was lost); hover the bake time for where it goes |
| `:help` | this help |
