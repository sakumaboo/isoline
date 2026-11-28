# The editor and its tools

How the editor, the shared edit crate, the language server, the live session and MCP
are built. How to use them is in the [editor guide](../guides/editor.md) and
[Scripts and agents](../guides/agents.md).

## Text is the source of truth

`isoline-editor` is a node canvas over the text: the canvas, the params pane and the
code pane are three views of one `.isoline` buffer.

- The canvas is derived from the AST: one node per `param`, `let`, `out`, `pass` and
  `block`, plus implicit-value nodes, with an edge for every name reference. A block
  node has a typed port per input and output.
- **Every canvas or params action is one text edit and one undo step.** The edit is
  computed against the spans of the last parse, applied to the buffer as a whole, and
  recorded in the shared history with a label (`moved mask`, `connected chip → mask`).
  So canvas edits show up in git exactly like hand edits. Edits are refused while the
  file is *unrecovered*, so they are never written against stale spans.
- Every edit re-parses (after 120 ms) and bakes the preview on a worker thread. While
  the file has errors, the preview, output tabs, params and thumbnails keep their last
  good state.
- While a file has syntax errors, the canvas follows the statements the parser
  recovered: each is typed by a check of the recovered statements whose diagnostics
  are dropped (they would only cascade), and each broken statement is an error node.

**Why:** a GUI-first file format does not diff or merge, and two sources of truth
drift. Keeping the text authoritative makes every edit reviewable and lets the CLI,
scripts and agents do anything the canvas does.

## `isoline-edit`

The graph model (nodes, ports, wires built from the text) and every structural edit
the canvas makes (wiring, rename, promote and inline, delete, duplicate, placement,
`uv` instances, quick expressions, the literal widgets' parsers, copy and paste,
completion, help text) live in the `isoline-edit` crate, which has no egui
dependency. Each edit is a pure function from text to text. `isoline graph` and live
session edits call the same functions as the canvas, so the bytes written are the
same, and the logic is unit-tested without a window.

Some modules, for orientation: `graph.rs` (the model), `args.rs` (call and expression
rows), `ports.rs` and `wiring.rs` (wiring as text edits), `refactor.rs` (rename,
promote, inline, duplicate, delete), `placement.rs` (`#[pos]`, `#[preview]`,
`#[collapsed]`, other attributes), `instances.rs` (`uv` nodes), `quick.rs` (quick
expressions), `palette.rs` (palette entries), `clip.rs` (copy and paste), `passes.rs`
(materialise), `pathops.rs` (path rows), `complete.rs` (completion, shared with the
LSP) and `help.rs` (hover help, shared by the canvas, the code pane, the palette and
the LSP).

The editor (`isoline-editor`, eframe and egui 0.37 with the wgpu renderer) keeps the
drawing and input handling: `canvas.rs`, `palette.rs`, `nodecode.rs` (on-node editors),
`history.rs` (undo), `keys.rs` (input split within a frame), `reload.rs` (changes on
disk), `export.rs`, `preview.rs` and `passcache.rs`. The CLI is also a library, and
`:bake` and File → Export… call `isoline_cli::cmd::build` in-process, so editor bakes
and `isoline build` cannot diverge (a test checks that an export's files are
byte-identical to the CLI's).

## Look and feel

The editor has two styles that share one palette and one 13 px monospace font:

- **Panes** (code, preview, params, diagnostics), the status line and overlays look
  like a terminal tool: box-drawing borders with the title in the top border, square
  corners, no shadows or gradients, dense rows, keyboard first. A focused pane draws
  its border and title in the accent colour.
- **The canvas** uses a "modern console" theme inspired by n8n, the only place with
  rounded corners.

Colours are the constants in `crates/isoline-editor/src/theme.rs`:

| Constant | Value | Used for |
|---|---|---|
| `BG` | `#0c0c0c` | window and pane background |
| `PANEL` | `#121212` | widget fill, overlays |
| `BORDER` | `#3a3a3a` | pane borders |
| `TEXT` | `#c8c8c8` | text; the stripe of `let` and `block` nodes |
| `DIM` | `#6c6c6c` | secondary text, node subtitles; the stripe of `uv` nodes |
| `ATTR` | `#3c3c3c` | `#[...]` attributes in code (drawn in `DIM` on the cursor's line) |
| `ACCENT` | `#ffb000` | selection, focus, the text cursor, highlighted wires and ports |
| `ERROR` | `#ff5f5f` | errors |
| `WARNING` | `#d7af5f` | warnings; the stripe of `param` nodes |
| `OK` | `#87af87` | success messages; the stripe of `out` nodes |
| `PASS` | `#5a6e96` | the stripe of `pass` nodes |
| `CANVAS_BG` | `#080808` | the canvas |
| `CANVAS_DOT` | `#2c2c2c` | the canvas dot grid |
| `NODE_FILL` | `#1a1a1a` | node bodies |
| `NODE_BORDER` | `#363636` | node borders |
| `PORT` | `#5a5a5a` | ports |
| `WIRE` | `#4a4a4a` | wires |

Spacing comes from the tokens in `theme.rs`, applied to egui's `Spacing` once in
`theme::apply`; panes, bars, dialogs and popups use them instead of pixel numbers:

| Token | Points | Used for |
|---|---|---|
| `GAP_XS` | 2 | between lines of a list, inside tight chips |
| `GAP_S` | 4 | between a label and its control, rows of a form, the pane title and its content |
| `GAP_M` | 8 | between adjacent controls and buttons, before a dialog's note |
| `GAP_L` | 12 | between sections of a dialog, above its footer |
| `PAD_PANE` | 8 | a pane's border to its content |
| `PAD_BAR` | 8 | the window's edge to the menu bar's and status line's content |
| `PAD_DIALOG` | 14 | a modal dialog's border to its content |
| `PAD_POPUP` | 8 | a popup, tooltip, toast or the palette to its content |
| `PAD_BUTTON` | 8 × 2 | inside a button |
| `ROW_H` | 20 | a control's and a menu row's height |

The row under the pointer or the keyboard is filled with `HOVER` (`#2a2a2a`) across
its full width: menu entries (egui's hovered, focused and pressed button fill), list
rows, the palette and the code completion list (`theme::highlight_row`). Menus whose
entries come and go build their separators with `widgets::Groups`, so a separator
only goes between two groups that both have entries: never first, last or doubled.

A dialog has a title and a rule, sections `GAP_L` apart, labels on one column and
values on a second, and its buttons right-aligned in a footer (`theme::footer`), with
the primary one rightmost in the accent colour (`theme::primary`). A choice with no
safe default (the disk conflict) has no primary. On a node, every input's value
(widget, chip or binding) starts on one column, one character past the longest name
of an input with a value (`canvas::value_col`).

Canvas details: the dot grid has a 20-unit pitch at 100% zoom, the same as the
placement grid, doubling when dots would be closer than 12 px. Nodes have 7-unit
corners and a 1 px border, are 32 units tall and at least 96 wide; subtitles hide
below 50% zoom, and sit at least 7 px under the node, clear of the cursor ring. The
kind stripe is 3 units wide. The border turns `ACCENT` when a node is hovered or a
drop target, and 2 px `ACCENT` (and the title `ACCENT`) when selected. The node under
the code cursor gets no amber: a dashed `CURSOR` (`#e0e0e0`) ring 4 px outside it
(5 on, 3 off, 1.5 px), so selection and cursor read apart and combine. An agent mark
is a solid `AGENT` ring 8 px outside, around the cursor ring. A node calling a
multi-pass builtin has a badge, two stacked squares in `PASS`, in its own slot right
of the title (the node is wider by the slot; a name that still does not fit ends in
`…`), with a tooltip (`passes::badge_tip`). Thumbnails take their frame's rounding and sit under every wire and node.
Ports have a 4.5-unit radius. Wires are cubic beziers with horizontal tangents,
1.5 px in the source type's colour; wires touching the node under the code cursor
are drawn on top, 2 px in `CURSOR`. Secondary wires (from a param or an implicit
value; `graph::secondary`) are dashed (6 on, 4 off) at a lower alpha, 1.2 px. A
`#[color]` node takes the colour as its stripe (muted 15% towards `NODE_FILL`) and
tints its header with 18% of it. The canvas zooms between 0.25× and 2×.

## Editor internals worth knowing

- **Input within a frame.** egui hands over a frame's input at once, so keys that
  change who has the keyboard split the frame (`keys.rs`): `i`, `Enter`, `a A I o O`,
  ``Ctrl+` `` and `:` stop NORMAL handling, and the rest of the frame goes to the
  text field that took the keyboard; `:w` typed in one burst runs `:w`. In INSERT,
  `Esc`, ``Ctrl+` `` and undo or redo wait until the text typed before them is in.
  egui reports ``Ctrl+` `` and `Ctrl+~` both as `Key::Backtick`.
- **The `?` help** is the `HELP` table in `app.rs`. A test checks it against the key
  handlers, so a new key binding needs a help row, and the
  [Editor keys](../reference/editor-keys.md) page is generated from it.
- **Undo** (`history.rs`) stores whole-text snapshots with the cursor, 200 steps.
  Undo and redo keys are handled before the code pane, so egui's own text undo never
  touches the buffer.
- **Reload** (`reload.rs`). The editor polls the open file's modification time and
  length every 500 ms and reads it once the stamp has held for one more poll, so a
  write in progress is not read half done. It compares a content hash with the text
  it last loaded or saved, so its own saves are no change. Unsaved edits merge with a
  line-based three-way merge (diff3: the text last loaded or saved, the buffer, the
  disk). The cursor and node editors are carried to the same line of the new text
  (`reload::map_offset`). Image inputs are polled the same way.
- **Completion** classifies its context from tokens, so it works while the statement
  does not parse; scope comes from the current AST, types from the last compile.
- **Preview bakes.** The preview worker keeps one shared GPU handle. After each GPU
  bake it reads the device's health: degraded adds a diagnostics line; lost shows in
  the status line and the next bake opens a new device. Three or more GPU bakes in a
  row, each over 3 s in all (compiles included), show the slow-bake hint
  (`bakeinfo::SlowBakes`, `bakeinfo::slow_hint`): on a compile-bound bake it names
  the compile time and suggests a pass, as the tooltip does; otherwise a GPU reset.
  `:gpu-reset` drops the device, the pipeline cache and the GPU pass cache (the CPU
  pass cache stays) and bakes again.
- **Compiling in the background** (#138). Before a GPU bake the worker asks
  `Gpu::needs_compile`. When a pipeline is missing, a side thread runs
  `Gpu::compile_staged` while the worker holds the job, and the UI shows
  `compiling… n s` over the last image (`Preview::poll_compile`). Each new job
  replaces the held one: a cached one bakes at once (the compile goes on and only
  fills the cache), an uncached one waits for the compile in flight, then has its
  own. One compile runs at a time, and only the newest job's is started, since a
  driver compile cannot be interrupted. The bake that waited reports the compile in
  its timing, so `compile_ms`, `cache_misses` and the slow-bake hint read as before.
  Thumbnail pipelines compile the same way, without the indicator. Most edits never
  get here: literals and non-structural params are uniforms
  ([Compiler](compiler.md#literals-as-uniforms)).
- **Thumbnails** are extra low-resolution outputs of the same program
  (`compile_with_extra_outputs`, also used by `isoline build --only`). While previews
  are hidden, no thumbnail program is built.

## Language server

`isoline lsp` lives in the `isoline-lsp` crate, built on `lsp-server` and `lsp-types`
(the synchronous scaffold rust-analyzer uses, with no async runtime). Every answer
comes from code the editor and the CLI already share:

| LSP request | From |
|---|---|
| `publishDiagnostics` | `isoline_lang::compile`: each diagnostic at its primary span, with its code, the label and notes in the message, and secondary labels as related information |
| `completion` | `isoline_edit::complete`: the code pane's `site`, `candidates`, `rank` and `insert`; a builtin writes its required arguments, with the first as a tab stop when the client supports snippets; each entry's documentation is its help tooltip |
| `signatureHelp` | `complete::hint`: one signature per overload (or the file's `fn`) |
| `hover` | `help::ident`, the signature as code |
| `definition` | the item's own name, or `help::definition` |
| `references` | `refactor::refs` for a param, `let`, block or pass; a `fn`'s calls by token |
| `prepareRename`, `rename` | `refactor::rename`, refused with its reason |
| `formatting` | `isoline_lang::fmt::format`; a file that does not parse gets no edits |
| `documentColor`, `colorPresentation` | `literal::colours`: the picked colour is written back in the same form, with a plain literal as a second choice for a call |
| `documentSymbol` | the file's items with their kind and type; a block's inputs and outputs as children |

Documents are synced whole and compiled on every change: graphs are small, and a full
compile is what the editor does per keystroke. Positions are UTF-16 columns. Rename
and formatting return one edit for the changed middle of the text, so the client's
cursor and folds survive.

The VS Code extension in `editors/vscode` is a TextMate grammar, a language
configuration and a `vscode-languageclient` client that starts `isoline lsp`. Its
TypeScript is built with `npm run compile` and is not part of the Cargo build or
tests.

## Live session

`crates/isoline-session` holds the protocol (`Core::handle`: the checks and the event
log), the session files, the endpoint (`interprocess`) and the client. The editor's
`session` module is the window-free editor side (`Agent` and the `Host` trait; its
tests drive a headless host over a real document and history), and `app/agent.rs`
implements `Host` for the app. `hello` and `events` are answered on the endpoint's own
thread, so a long poll never waits for a frame; every other command runs on the UI
thread between frames. Live edits run `graph::edit::apply`, the CLI's code, on the
buffer. The wire format is in [Session protocol](../reference/session-protocol.md).

**Why local only, with a token:** the session can read and edit the user's buffer, so
it must not be reachable from the network or by other users. The `as` name is a
label, not an identity; the token is the only gate.

## MCP

`isoline mcp` is a thin adapter: the CLI comes first, and a capability exists in MCP
only because a command has it.

- **Tools are commands.** The tool list is derived from the clap tree
  (`isoline_cli::cli::Cli`), one tool per leaf, with an input schema derived from the
  arguments ([Session protocol](../reference/session-protocol.md#mcp)).
- **Same code path.** A call is turned back into the command's argument list
  (options, then `--` and the positionals), parsed by clap, and run in-process by
  `cli::run`, the function `main` calls, on a blocking thread with its output
  captured. Every command prints through `isoline_cli::out` (`out!`, `outln!`,
  `errln!` and `Term`), which writes to a thread-local buffer inside `out::capture`,
  so nothing a command prints reaches the protocol's stdout.
- **SDK.** The official Rust SDK, `rmcp` (server and stdio transport; `list_tools`
  and `call_tool` implemented by hand over the derived table), on a tokio runtime
  that exists only inside `isoline mcp`.
- **Tests.** `crates/isoline-cli/tests/mcp.rs` speaks raw JSON-RPC to an in-process
  server over an in-memory pipe, and to the `isoline mcp` binary next to the stand-in
  editor of `tests/session.rs`, for the session tools.

**Why derive and not hand-write:** a second implementation of each command would
drift; deriving the tools from the clap tree means a new command or flag reaches MCP
with no extra code.
