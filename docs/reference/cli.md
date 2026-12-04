# CLI commands

<!-- Generated from the `isoline` command tree; do not edit by hand. A test fails
     when this file is out of date: regenerate it with
     `ISOLINE_BLESS=1 cargo test -p isoline-cli cli_doc`. -->

Every `isoline` command with its arguments and flags, as `isoline COMMAND --help`
prints them. [Baking from the command line](../guides/cli.md) explains how to use
them, and [Scripts and agents](../guides/agents.md) covers `graph`, `session`
and `mcp`. Every command exits with 0 (success), 1 (diagnostics), 2 (usage) or
3 (I/O or GPU failure).

- [`isoline build`](#isoline-build): Bake graphs to image files
- [`isoline check`](#isoline-check): Parse and type-check graphs, print diagnostics (no bake)
- [`isoline fmt`](#isoline-fmt): Rewrite graphs in canonical form (idempotent; keeps comments)
- [`isoline watch`](#isoline-watch): Rebuild on change (debounced); keeps running through errors
- [`isoline ir`](#isoline-ir): Dump the optimised IR or the generated WGSL of a graph
- [`isoline nodes`](#isoline-nodes): List builtins, or a graph file's blocks and fns; show one's signature and docs
- [`isoline graph`](#isoline-graph): Inspect and edit a graph as the editor does (for scripts and agents)
  - [`isoline graph show`](#isoline-graph-show): Every node (kind, subtitle, #[pos], flags, input rows and outputs), wire and diagnostic
  - [`isoline graph text`](#isoline-graph-text): The graph's source text: the file's, or with --live the editor's buffer (unsaved edits included)
  - [`isoline graph node`](#isoline-graph-node): One node in full: its rows, code, span, help, deps and users
  - [`isoline graph deps`](#isoline-graph-deps): The nodes upstream of NODE (what it reads), breadth first
  - [`isoline graph users`](#isoline-graph-users): The nodes downstream of NODE (what reads it), breadth first
  - [`isoline graph doc`](#isoline-graph-doc): The editor's help for a node of FILE, a fn of it, a builtin or uv / texel
  - [`isoline graph add`](#isoline-graph-add): Add a palette entry (`fbm`, `empty block`, `param float`, `out`, `multiply`, a fn of the file) or a quick expression (`(_ + 7) / 4`)
  - [`isoline graph rm`](#isoline-graph-rm): Delete nodes by the editor's rules: their readers get a literal default; uv@CONSUMER deletes an implicit value's node
  - [`isoline graph rename`](#isoline-graph-rename): Rename a node and every reference to it, scope-aware
  - [`isoline graph mv`](#isoline-graph-mv): Move a node to canvas position X,Y (snapped to the grid)
  - [`isoline graph wire`](#isoline-graph-wire): Wire FROM[.OUTPUT] into TO.INPUT (or onto a plain node: TO); FROM may be uv, texel, pi or tau
  - [`isoline graph unwire`](#isoline-graph-unwire): Remove the wire into TO.INPUT (or onto TO): the input reverts as in the editor
  - [`isoline graph set`](#isoline-graph-set): Set TO (NODE.INPUT) to a literal, checked like the editor's widgets (`0.25`, `4`, `#ff8800`, `rgb8(255, 136, 0)`, `0.5, 0.5`), or to an expression (`k * 2`, `fbm(uv) * 0.5`)
  - [`isoline graph set-code`](#isoline-graph-set-code): Replace a node's code: its whole statement (`let a = …`, `block b(…) { … }`), or for a let, out, param or pass just the expression after `=`. Checked like every edit: the result must compile
  - [`isoline graph dup`](#isoline-graph-dup): Duplicate a node (and its own uv node), under a fresh name
  - [`isoline graph promote`](#isoline-graph-promote): Turn a let into a block
  - [`isoline graph inline`](#isoline-graph-inline): Turn a block back into lets
  - [`isoline graph materialise`](#isoline-graph-materialise): Turn a let into a pass: computed once on a grid, then sampled
  - [`isoline graph dematerialise`](#isoline-graph-dematerialise): Turn a pass back into a plain let (drops its `with` settings)
  - [`isoline graph collapse`](#isoline-graph-collapse): Collapse a node to its header (#[collapsed]); --off expands it
  - [`isoline graph preview`](#isoline-graph-preview): Show a node's thumbnail (#[preview]), of --output for a block; --off hides it
  - [`isoline graph export`](#isoline-graph-export): Export an output, or with --off make it preview-only (#[export(false)])
  - [`isoline graph size`](#isoline-graph-size): Give an output its own export size (#[size(W, H)]); --off goes back to the bake size
  - [`isoline graph apply`](#isoline-graph-apply): Apply a list of edits, all or nothing: inline JSON, a JSON file, or `-` for stdin
- [`isoline session`](#isoline-session): Drive the running editor from outside (a script, an agent, …): see what the user sees, point things out, drive the view (graph … --live edits)
  - [`isoline session ls`](#isoline-session-ls): The running editors: pid, file, dirty flag, what external programs may do
  - [`isoline session state`](#isoline-session-state): What the user sees: file, mode, focus, selection, cursor, view, preview, diagnostics, the last preview bake (where its time went, the GPU and its health), and the change counter
  - [`isoline session events`](#isoline-session-events): The events after change counter N (selection, edit, mode, focus, saved, reloaded, …); --wait long-polls for the next one
  - [`isoline session select`](#isoline-session-select): Select nodes on the canvas
  - [`isoline session focus`](#isoline-session-focus): Select a node and frame it
  - [`isoline session frame`](#isoline-session-frame): Frame every node, or the selection
  - [`isoline session open`](#isoline-session-open): Open a node's code editor
  - [`isoline session preview`](#isoline-session-preview): Show an output in the preview pane
  - [`isoline session cursor`](#isoline-session-cursor): Move the code cursor to LINE[:COL] (1-based)
  - [`isoline session mode`](#isoline-session-mode): Switch the editor to NORMAL or INSERT
  - [`isoline session mark`](#isoline-session-mark): Point something out: outline nodes, or underline code (`--code L1:C1-L2:C2`), in the session colour with `NAME: label`
  - [`isoline session unmark`](#isoline-session-unmark): Remove a mark by id, or all of them
  - [`isoline session gpu-reset`](#isoline-session-gpu-reset): Reset the preview's GPU: drop its device and pipelines and re-bake on a new one (bakes turned slow, or the device was lost)
  - [`isoline session toast`](#isoline-session-toast): Show a short message in the editor, as `NAME: text`
  - [`isoline session save`](#isoline-session-save): Save the editor's buffer to its file, as the user's save does (formatted when it parses). Refused when external access is read-only or off, when the buffer has no file, or when the file changed on disk
  - [`isoline session snapshot`](#isoline-session-snapshot): Save a PNG of the preview, the canvas pane, or a node's thumbnail. It first waits (up to --wait) for the preview bake of the latest edit; the answer's `stale` says whether the image is older than the buffer
- [`isoline lsp`](#isoline-lsp): Run the language server on stdin/stdout (for VS Code, Neovim, Zed, …)
- [`isoline init`](#isoline-init): Write an isoline.toml and an example graph
- [`isoline mcp`](#isoline-mcp): Serve the commands above to an MCP client (Claude Code, Claude Desktop, …) over stdin/stdout, and the running editor through them
- [`isoline edit`](#isoline-edit): Launch the editor (the separate `isoline-editor` binary)
- [`isoline self-update`](#isoline-self-update): Reinstall isoline from a clone of the repository, even while `isoline mcp`, `isoline lsp` or the editor runs: move the installed binaries aside, then `cargo install` them again

## isoline

```text
Math-first procedural textures and SDFs, as code.

Usage: isoline <COMMAND>

Commands:
  build        Bake graphs to image files
  check        Parse and type-check graphs, print diagnostics (no bake)
  fmt          Rewrite graphs in canonical form (idempotent; keeps comments)
  watch        Rebuild on change (debounced); keeps running through errors
  ir           Dump the optimised IR or the generated WGSL of a graph
  nodes        List builtins, or a graph file's blocks and fns; show one's signature and docs
  graph        Inspect and edit a graph as the editor does (for scripts and agents)
  session      Drive the running editor from outside (a script, an agent, …): see what the user sees, point things out, drive the view (graph … --live edits)
  lsp          Run the language server on stdin/stdout (for VS Code, Neovim, Zed, …)
  init         Write an isoline.toml and an example graph
  mcp          Serve the commands above to an MCP client (Claude Code, Claude Desktop, …) over stdin/stdout, and the running editor through them
  edit         Launch the editor (the separate `isoline-editor` binary)
  self-update  Reinstall isoline from a clone of the repository, even while `isoline mcp`, `isoline lsp` or the editor runs: move the installed binaries aside, then `cargo install` them again
  help         Print this message or the help of the given subcommand(s)

Options:
  -h, --help
          Print help

  -V, --version
          Print version
```

## isoline build

```text
Bake graphs to image files

Usage: isoline build [OPTIONS] [PATHS]...

Arguments:
  [PATHS]...
          Graph files or directories (default: every target in the nearest isoline.toml)

Options:
      --size <SIZE>
          Output size: N or WxH (outputs with their own `#[size]` keep it)

      --scale <SCALE>
          Multiply every output's size by this, keeping their ratios: 0.25, 0.5, 2, 4, or any factor such as 1/3 (default 1)

      --out <OUT>
          Output directory (default: the manifest's out_dir, or ./out)

      --backend <BACKEND>
          Which backend bakes: auto (the GPU when there is one, else the CPU), cpu or gpu

          Possible values:
          - auto: GPU if an adapter is available, else CPU
          - cpu:  Deterministic reference backend (bit-identical everywhere)
          - gpu:  Headless wgpu compute

      --format <FORMAT>
          Image format (default: the manifest's, else png)

          [possible values: png, exr]

      --bits <BITS>
          Bits per channel: 8|16 for PNG, 16|32 for EXR (default depends on output type)

      --only <ONLY>
          Bake only these (comma-separated): outputs, or any top-level `let`, param or block output (`terrain.height`)

      --manifest <MANIFEST>
          Use this manifest instead of searching for isoline.toml

      --force
          Bake even if the outputs are up to date

      --tile <NxM>
          Also write `NAME.tiled.png`, each output repeated N×M times (N or NxM, up to 16), to check seams by eye

      --param <NAME=VALUE>
          Override a param (repeatable): --param scale=8, --param offset=0.1,0.0, --param tint=#ffcd75

      --seed <SEED>
          Global seed mixed into every node

      --message-format <MESSAGE_FORMAT>
          [default: human]
          [possible values: human, json]

  -h, --help
          Print help (see a summary with '-h')
```

## isoline check

```text
Parse and type-check graphs, print diagnostics (no bake)

Usage: isoline check [OPTIONS] [PATHS]...

Arguments:
  [PATHS]...
          Graph files or directories (default: the manifest's targets); with --live, at most one FILE: the editor that has it open

Options:
      --seams
          Also measure tiling seams numerically (exit 1 if an output does not tile)

      --size <SIZE>
          With --seams: the size to measure at, N or WxH (non-square works)

          [default: 256]

      --live
          Check the running editor's buffer (unsaved edits included) instead of files

      --session <PID|FILE>
          With --live: the editor, by pid or file (default: the one with FILE open, else the only one)

      --param <NAME=VALUE>
          Override a param (repeatable): --param scale=8, --param offset=0.1,0.0, --param tint=#ffcd75

      --seed <SEED>
          Global seed mixed into every node

      --message-format <MESSAGE_FORMAT>
          [default: human]
          [possible values: human, json]

  -h, --help
          Print help
```

## isoline fmt

```text
Rewrite graphs in canonical form (idempotent; keeps comments)

Usage: isoline fmt [OPTIONS] [PATHS]...

Arguments:
  [PATHS]...
          Graph files or directories (default: the manifest's targets)

Options:
      --check
          Don't write; exit 1 if any file is not formatted

      --paths <PATH_MODE>
          Also rewrite every path argument (`image("…")`) relative to the graph's folder or absolute. A file on another drive stays absolute

          [possible values: relative, absolute]

      --message-format <MESSAGE_FORMAT>
          [default: human]
          [possible values: human, json]

  -h, --help
          Print help
```

## isoline watch

```text
Rebuild on change (debounced); keeps running through errors

Usage: isoline watch [OPTIONS] [PATHS]...

Arguments:
  [PATHS]...
          Graph files or directories (default: every target in the nearest isoline.toml)

Options:
      --size <SIZE>
          Output size: N or WxH (outputs with their own `#[size]` keep it)

      --scale <SCALE>
          Multiply every output's size by this, keeping their ratios: 0.25, 0.5, 2, 4, or any factor such as 1/3 (default 1)

      --out <OUT>
          Output directory (default: the manifest's out_dir, or ./out)

      --backend <BACKEND>
          Which backend bakes: auto (the GPU when there is one, else the CPU), cpu or gpu

          Possible values:
          - auto: GPU if an adapter is available, else CPU
          - cpu:  Deterministic reference backend (bit-identical everywhere)
          - gpu:  Headless wgpu compute

      --format <FORMAT>
          Image format (default: the manifest's, else png)

          [possible values: png, exr]

      --bits <BITS>
          Bits per channel: 8|16 for PNG, 16|32 for EXR (default depends on output type)

      --only <ONLY>
          Bake only these (comma-separated): outputs, or any top-level `let`, param or block output (`terrain.height`)

      --manifest <MANIFEST>
          Use this manifest instead of searching for isoline.toml

      --force
          Bake even if the outputs are up to date

      --tile <NxM>
          Also write `NAME.tiled.png`, each output repeated N×M times (N or NxM, up to 16), to check seams by eye

      --param <NAME=VALUE>
          Override a param (repeatable): --param scale=8, --param offset=0.1,0.0, --param tint=#ffcd75

      --seed <SEED>
          Global seed mixed into every node

      --message-format <MESSAGE_FORMAT>
          [default: human]
          [possible values: human, json]

  -h, --help
          Print help (see a summary with '-h')
```

## isoline ir

```text
Dump the optimised IR or the generated WGSL of a graph

Usage: isoline ir [OPTIONS] <FILE>

Arguments:
  <FILE>


Options:
      --emit <EMIT>
          What to print

          Possible values:
          - ir:   The optimised scalar SSA IR
          - wgsl: The generated WGSL compute shader (one per stage for a graph with passes)

          [default: ir]

      --size <SIZE>
          Texture size the program is compiled for (affects `texel`)

          [default: 1024]

      --param <NAME=VALUE>
          Override a param (repeatable): --param scale=8, --param offset=0.1,0.0, --param tint=#ffcd75

      --seed <SEED>
          Global seed mixed into every node

  -h, --help
          Print help (see a summary with '-h')
```

## isoline nodes

```text
List builtins, or a graph file's blocks and fns; show one's signature and docs

Usage: isoline nodes [OPTIONS] [TARGET] [NAME]

Arguments:
  [TARGET]
          A builtin's name, or a graph file (`.isoline`) to list its blocks and `fn`s

  [NAME]
          With a graph file: the block or `fn` to show

Options:
      --search <TEXT>
          List only the builtins whose name or doc contains TEXT (any case); an operator symbol (+ - * / %) lists its operator nodes

      --category <CATEGORY>
          List only the builtins of this category

          [possible values: domain, noise, pattern, "sdf primitive", "sdf operator", "sdf → mask", adjust, derived, multi-pass, color, output, math, image]

      --markdown
          Print the builtin catalogue as Markdown (for docs)

      --json
          Print JSON instead of text

  -h, --help
          Print help
```

## isoline graph

```text
Inspect and edit a graph as the editor does (for scripts and agents)

Usage: isoline graph <COMMAND>

Commands:
  show           Every node (kind, subtitle, #[pos], flags, input rows and outputs), wire and diagnostic
  text           The graph's source text: the file's, or with --live the editor's buffer (unsaved edits included)
  node           One node in full: its rows, code, span, help, deps and users
  deps           The nodes upstream of NODE (what it reads), breadth first
  users          The nodes downstream of NODE (what reads it), breadth first
  doc            The editor's help for a node of FILE, a fn of it, a builtin or uv / texel
  add            Add a palette entry (`fbm`, `empty block`, `param float`, `out`, `multiply`, a fn of the file) or a quick expression (`(_ + 7) / 4`)
  rm             Delete nodes by the editor's rules: their readers get a literal default; uv@CONSUMER deletes an implicit value's node
  rename         Rename a node and every reference to it, scope-aware
  mv             Move a node to canvas position X,Y (snapped to the grid)
  wire           Wire FROM[.OUTPUT] into TO.INPUT (or onto a plain node: TO); FROM may be uv, texel, pi or tau
  unwire         Remove the wire into TO.INPUT (or onto TO): the input reverts as in the editor
  set            Set TO (NODE.INPUT) to a literal, checked like the editor's widgets (`0.25`, `4`, `#ff8800`, `rgb8(255, 136, 0)`, `0.5, 0.5`), or to an expression (`k * 2`, `fbm(uv) * 0.5`)
  set-code       Replace a node's code: its whole statement (`let a = …`, `block b(…) { … }`), or for a let, out, param or pass just the expression after `=`. Checked like every edit: the result must compile
  dup            Duplicate a node (and its own uv node), under a fresh name
  promote        Turn a let into a block
  inline         Turn a block back into lets
  materialise    Turn a let into a pass: computed once on a grid, then sampled
  dematerialise  Turn a pass back into a plain let (drops its `with` settings)
  collapse       Collapse a node to its header (#[collapsed]); --off expands it
  preview        Show a node's thumbnail (#[preview]), of --output for a block; --off hides it
  export         Export an output, or with --off make it preview-only (#[export(false)])
  size           Give an output its own export size (#[size(W, H)]); --off goes back to the bake size
  apply          Apply a list of edits, all or nothing: inline JSON, a JSON file, or `-` for stdin
  help           Print this message or the help of the given subcommand(s)

Options:
  -h, --help
          Print help
```

## isoline graph show

```text
Every node (kind, subtitle, #[pos], flags, input rows and outputs), wire and diagnostic

Usage: isoline graph show [OPTIONS] <FILE>

Arguments:
  <FILE>
          The graph file (.isoline); with --live, the editor that has it open

Options:
      --json


      --live
          Work on the running editor's buffer (unsaved edits included) instead of the file: an edit becomes one undo step labelled "external: …" there (or with the --as name)

      --session <PID|FILE>
          With --live: the editor, by pid or file (default: the one with FILE open)

  -h, --help
          Print help
```

## isoline graph text

```text
The graph's source text: the file's, or with --live the editor's buffer (unsaved edits included)

Usage: isoline graph text [OPTIONS] <FILE>

Arguments:
  <FILE>
          The graph file (.isoline); with --live, the editor that has it open

Options:
      --json
          Print one JSON object: the text, and with --live the buffer's revision

      --live
          Work on the running editor's buffer (unsaved edits included) instead of the file: an edit becomes one undo step labelled "external: …" there (or with the --as name)

      --session <PID|FILE>
          With --live: the editor, by pid or file (default: the one with FILE open)

  -h, --help
          Print help
```

## isoline graph node

```text
One node in full: its rows, code, span, help, deps and users

Usage: isoline graph node [OPTIONS] <FILE> <NODE>

Arguments:
  <FILE>
          The graph file (.isoline); with --live, the editor that has it open

  <NODE>
          The node: NAME, KIND:NAME (`out:height`) or uv@CONSUMER

Options:
      --json


      --live
          Work on the running editor's buffer (unsaved edits included) instead of the file: an edit becomes one undo step labelled "external: …" there (or with the --as name)

      --session <PID|FILE>
          With --live: the editor, by pid or file (default: the one with FILE open)

  -h, --help
          Print help
```

## isoline graph deps

```text
The nodes upstream of NODE (what it reads), breadth first

Usage: isoline graph deps [OPTIONS] <FILE> <NODE>

Arguments:
  <FILE>
          The graph file (.isoline); with --live, the editor that has it open

  <NODE>
          The node: NAME, KIND:NAME (`out:height`) or uv@CONSUMER

Options:
      --depth <DEPTH>
          At most this many wires away (default: all)

      --json


      --live
          Work on the running editor's buffer (unsaved edits included) instead of the file: an edit becomes one undo step labelled "external: …" there (or with the --as name)

      --session <PID|FILE>
          With --live: the editor, by pid or file (default: the one with FILE open)

  -h, --help
          Print help
```

## isoline graph users

```text
The nodes downstream of NODE (what reads it), breadth first

Usage: isoline graph users [OPTIONS] <FILE> <NODE>

Arguments:
  <FILE>
          The graph file (.isoline); with --live, the editor that has it open

  <NODE>
          The node: NAME, KIND:NAME (`out:height`) or uv@CONSUMER

Options:
      --depth <DEPTH>
          At most this many wires away (default: all)

      --json


      --live
          Work on the running editor's buffer (unsaved edits included) instead of the file: an edit becomes one undo step labelled "external: …" there (or with the --as name)

      --session <PID|FILE>
          With --live: the editor, by pid or file (default: the one with FILE open)

  -h, --help
          Print help
```

## isoline graph doc

```text
The editor's help for a node of FILE, a fn of it, a builtin or uv / texel

Usage: isoline graph doc [OPTIONS] <FILE> <NAME>

Arguments:
  <FILE>
          The graph file (.isoline); with --live, the editor that has it open

  <NAME>
          A node or fn of FILE, a builtin (`fbm`), `uv` or `texel`

Options:
      --json


      --live
          Work on the running editor's buffer (unsaved edits included) instead of the file: an edit becomes one undo step labelled "external: …" there (or with the --as name)

      --session <PID|FILE>
          With --live: the editor, by pid or file (default: the one with FILE open)

  -h, --help
          Print help
```

## isoline graph add

```text
Add a palette entry (`fbm`, `empty block`, `param float`, `out`, `multiply`, a fn of the file) or a quick expression (`(_ + 7) / 4`)

Usage: isoline graph add [OPTIONS] <FILE> <ENTRY>

Arguments:
  <FILE>
          The graph file (.isoline); with --live, the editor that has it open

  <ENTRY>
          A palette entry (`fbm`, `worley`, `empty block`, `param float`, `out`, `multiply`, a fn of the file) or an expression, `_` for the --from input (`_ * 0.5`, `uv.x * 4`)

Options:
      --name <NAME>
          Name the new node (default: one derived from the entry)

      --at <AT>
          Canvas position X,Y (default: free space right of --from, else of the graph)

      --from <FROM>
          Wire the new node from NODE[.OUTPUT], into its first input that takes its type as it is (else one that converts it, with a warning)

      --dry-run
          Don't write: print the change as a unified diff

      --json
          Print one JSON object: the edits made, new / changed / removed statements, and diagnostics (with --dry-run, the diff too)

      --live
          Work on the running editor's buffer (unsaved edits included) instead of the file: an edit becomes one undo step labelled "external: …" there (or with the --as name)

      --session <PID|FILE>
          With --live: the editor, by pid or file (default: the one with FILE open)

      --as <NAME>
          With --live: who the edit is from, shown in the editor's undo label and event log (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline graph rm

```text
Delete nodes by the editor's rules: their readers get a literal default; uv@CONSUMER deletes an implicit value's node

Usage: isoline graph rm [OPTIONS] <FILE> <NODES>...

Arguments:
  <FILE>
          The graph file (.isoline); with --live, the editor that has it open

  <NODES>...
          The nodes to delete: NAME, KIND:NAME or uv@CONSUMER

Options:
      --dry-run
          Don't write: print the change as a unified diff

      --json
          Print one JSON object: the edits made, new / changed / removed statements, and diagnostics (with --dry-run, the diff too)

      --live
          Work on the running editor's buffer (unsaved edits included) instead of the file: an edit becomes one undo step labelled "external: …" there (or with the --as name)

      --session <PID|FILE>
          With --live: the editor, by pid or file (default: the one with FILE open)

      --as <NAME>
          With --live: who the edit is from, shown in the editor's undo label and event log (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline graph rename

```text
Rename a node and every reference to it, scope-aware

Usage: isoline graph rename [OPTIONS] <FILE> <NODE> <TO>

Arguments:
  <FILE>
          The graph file (.isoline); with --live, the editor that has it open

  <NODE>
          The node to rename

  <TO>
          Its new name

Options:
      --dry-run
          Don't write: print the change as a unified diff

      --json
          Print one JSON object: the edits made, new / changed / removed statements, and diagnostics (with --dry-run, the diff too)

      --live
          Work on the running editor's buffer (unsaved edits included) instead of the file: an edit becomes one undo step labelled "external: …" there (or with the --as name)

      --session <PID|FILE>
          With --live: the editor, by pid or file (default: the one with FILE open)

      --as <NAME>
          With --live: who the edit is from, shown in the editor's undo label and event log (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline graph mv

```text
Move a node to canvas position X,Y (snapped to the grid)

Usage: isoline graph mv [OPTIONS] <FILE> <NODE> <AT>

Arguments:
  <FILE>
          The graph file (.isoline); with --live, the editor that has it open

  <NODE>
          The node to move: NAME, KIND:NAME or uv@CONSUMER

  <AT>
          The canvas position X,Y, in grid units (`120,-40`)

Options:
      --dry-run
          Don't write: print the change as a unified diff

      --json
          Print one JSON object: the edits made, new / changed / removed statements, and diagnostics (with --dry-run, the diff too)

      --live
          Work on the running editor's buffer (unsaved edits included) instead of the file: an edit becomes one undo step labelled "external: …" there (or with the --as name)

      --session <PID|FILE>
          With --live: the editor, by pid or file (default: the one with FILE open)

      --as <NAME>
          With --live: who the edit is from, shown in the editor's undo label and event log (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline graph wire

```text
Wire FROM[.OUTPUT] into TO.INPUT (or onto a plain node: TO); FROM may be uv, texel, pi or tau

Usage: isoline graph wire [OPTIONS] <FILE> <FROM> <TO>

Arguments:
  <FILE>
          The graph file (.isoline); with --live, the editor that has it open

  <FROM>
          The source: NODE or NODE.OUTPUT (its first output by default), or `uv` / `texel` for the target's own implicit value

  <TO>
          The target: NODE.INPUT for a node with input rows, else the plain node NODE (an `out`, a plain `let`)

Options:
      --dry-run
          Don't write: print the change as a unified diff

      --json
          Print one JSON object: the edits made, new / changed / removed statements, and diagnostics (with --dry-run, the diff too)

      --live
          Work on the running editor's buffer (unsaved edits included) instead of the file: an edit becomes one undo step labelled "external: …" there (or with the --as name)

      --session <PID|FILE>
          With --live: the editor, by pid or file (default: the one with FILE open)

      --as <NAME>
          With --live: who the edit is from, shown in the editor's undo label and event log (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline graph unwire

```text
Remove the wire into TO.INPUT (or onto TO): the input reverts as in the editor

Usage: isoline graph unwire [OPTIONS] <FILE> <TO>

Arguments:
  <FILE>
          The graph file (.isoline); with --live, the editor that has it open

  <TO>
          The wired input: NODE.INPUT, or a plain NODE

Options:
      --from <FROM>
          Which source, when several are wired there

      --dry-run
          Don't write: print the change as a unified diff

      --json
          Print one JSON object: the edits made, new / changed / removed statements, and diagnostics (with --dry-run, the diff too)

      --live
          Work on the running editor's buffer (unsaved edits included) instead of the file: an edit becomes one undo step labelled "external: …" there (or with the --as name)

      --session <PID|FILE>
          With --live: the editor, by pid or file (default: the one with FILE open)

      --as <NAME>
          With --live: who the edit is from, shown in the editor's undo label and event log (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline graph set

```text
Set TO (NODE.INPUT) to a literal, checked like the editor's widgets (`0.25`, `4`, `#ff8800`, `rgb8(255, 136, 0)`, `0.5, 0.5`), or to an expression (`k * 2`, `fbm(uv) * 0.5`)

Usage: isoline graph set [OPTIONS] <FILE> <TO> <VALUE>

Arguments:
  <FILE>
          The graph file (.isoline); with --live, the editor that has it open

  <TO>
          The input: NODE.INPUT (`noise.freq`, `mask.soft`)

  <VALUE>
          The value: a literal of the input's type, an enum choice, or an expression (names other nodes, so it wires them)

Options:
      --dry-run
          Don't write: print the change as a unified diff

      --json
          Print one JSON object: the edits made, new / changed / removed statements, and diagnostics (with --dry-run, the diff too)

      --live
          Work on the running editor's buffer (unsaved edits included) instead of the file: an edit becomes one undo step labelled "external: …" there (or with the --as name)

      --session <PID|FILE>
          With --live: the editor, by pid or file (default: the one with FILE open)

      --as <NAME>
          With --live: who the edit is from, shown in the editor's undo label and event log (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline graph set-code

```text
Replace a node's code: its whole statement (`let a = …`, `block b(…) { … }`), or for a let, out, param or pass just the expression after `=`. Checked like every edit: the result must compile

Usage: isoline graph set-code [OPTIONS] <FILE> <NODE> <CODE>

Arguments:
  <FILE>
          The graph file (.isoline); with --live, the editor that has it open

  <NODE>
          The node: NAME or KIND:NAME (`out:height`)

  <CODE>
          The new code: a whole statement starting with its keyword, or an expression (`uv.y * k + 0.5`) for the value after `=`

Options:
      --dry-run
          Don't write: print the change as a unified diff

      --json
          Print one JSON object: the edits made, new / changed / removed statements, and diagnostics (with --dry-run, the diff too)

      --live
          Work on the running editor's buffer (unsaved edits included) instead of the file: an edit becomes one undo step labelled "external: …" there (or with the --as name)

      --session <PID|FILE>
          With --live: the editor, by pid or file (default: the one with FILE open)

      --as <NAME>
          With --live: who the edit is from, shown in the editor's undo label and event log (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline graph dup

```text
Duplicate a node (and its own uv node), under a fresh name

Usage: isoline graph dup [OPTIONS] <FILE> <NODE>

Arguments:
  <FILE>
          The graph file (.isoline); with --live, the editor that has it open

  <NODE>
          The node to duplicate

Options:
      --dry-run
          Don't write: print the change as a unified diff

      --json
          Print one JSON object: the edits made, new / changed / removed statements, and diagnostics (with --dry-run, the diff too)

      --live
          Work on the running editor's buffer (unsaved edits included) instead of the file: an edit becomes one undo step labelled "external: …" there (or with the --as name)

      --session <PID|FILE>
          With --live: the editor, by pid or file (default: the one with FILE open)

      --as <NAME>
          With --live: who the edit is from, shown in the editor's undo label and event log (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline graph promote

```text
Turn a let into a block

Usage: isoline graph promote [OPTIONS] <FILE> <NODE>

Arguments:
  <FILE>
          The graph file (.isoline); with --live, the editor that has it open

  <NODE>
          The let to promote

Options:
      --dry-run
          Don't write: print the change as a unified diff

      --json
          Print one JSON object: the edits made, new / changed / removed statements, and diagnostics (with --dry-run, the diff too)

      --live
          Work on the running editor's buffer (unsaved edits included) instead of the file: an edit becomes one undo step labelled "external: …" there (or with the --as name)

      --session <PID|FILE>
          With --live: the editor, by pid or file (default: the one with FILE open)

      --as <NAME>
          With --live: who the edit is from, shown in the editor's undo label and event log (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline graph inline

```text
Turn a block back into lets

Usage: isoline graph inline [OPTIONS] <FILE> <NODE>

Arguments:
  <FILE>
          The graph file (.isoline); with --live, the editor that has it open

  <NODE>
          The block to inline

Options:
      --dry-run
          Don't write: print the change as a unified diff

      --json
          Print one JSON object: the edits made, new / changed / removed statements, and diagnostics (with --dry-run, the diff too)

      --live
          Work on the running editor's buffer (unsaved edits included) instead of the file: an edit becomes one undo step labelled "external: …" there (or with the --as name)

      --session <PID|FILE>
          With --live: the editor, by pid or file (default: the one with FILE open)

      --as <NAME>
          With --live: who the edit is from, shown in the editor's undo label and event log (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline graph materialise

```text
Turn a let into a pass: computed once on a grid, then sampled

Usage: isoline graph materialise [OPTIONS] <FILE> <NODE>

Arguments:
  <FILE>
          The graph file (.isoline); with --live, the editor that has it open

  <NODE>
          The let to materialise

Options:
      --dry-run
          Don't write: print the change as a unified diff

      --json
          Print one JSON object: the edits made, new / changed / removed statements, and diagnostics (with --dry-run, the diff too)

      --live
          Work on the running editor's buffer (unsaved edits included) instead of the file: an edit becomes one undo step labelled "external: …" there (or with the --as name)

      --session <PID|FILE>
          With --live: the editor, by pid or file (default: the one with FILE open)

      --as <NAME>
          With --live: who the edit is from, shown in the editor's undo label and event log (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline graph dematerialise

```text
Turn a pass back into a plain let (drops its `with` settings)

Usage: isoline graph dematerialise [OPTIONS] <FILE> <NODE>

Arguments:
  <FILE>
          The graph file (.isoline); with --live, the editor that has it open

  <NODE>
          The pass to turn back into a let

Options:
      --dry-run
          Don't write: print the change as a unified diff

      --json
          Print one JSON object: the edits made, new / changed / removed statements, and diagnostics (with --dry-run, the diff too)

      --live
          Work on the running editor's buffer (unsaved edits included) instead of the file: an edit becomes one undo step labelled "external: …" there (or with the --as name)

      --session <PID|FILE>
          With --live: the editor, by pid or file (default: the one with FILE open)

      --as <NAME>
          With --live: who the edit is from, shown in the editor's undo label and event log (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline graph collapse

```text
Collapse a node to its header (#[collapsed]); --off expands it

Usage: isoline graph collapse [OPTIONS] <FILE> <NODE>

Arguments:
  <FILE>
          The graph file (.isoline); with --live, the editor that has it open

  <NODE>
          The node to collapse

Options:
      --off
          Expand it instead

      --dry-run
          Don't write: print the change as a unified diff

      --json
          Print one JSON object: the edits made, new / changed / removed statements, and diagnostics (with --dry-run, the diff too)

      --live
          Work on the running editor's buffer (unsaved edits included) instead of the file: an edit becomes one undo step labelled "external: …" there (or with the --as name)

      --session <PID|FILE>
          With --live: the editor, by pid or file (default: the one with FILE open)

      --as <NAME>
          With --live: who the edit is from, shown in the editor's undo label and event log (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline graph preview

```text
Show a node's thumbnail (#[preview]), of --output for a block; --off hides it

Usage: isoline graph preview [OPTIONS] <FILE> <NODE>

Arguments:
  <FILE>
          The graph file (.isoline); with --live, the editor that has it open

  <NODE>
          The node

Options:
      --output <OUTPUT>
          The block output to show (default: its first)

      --off
          Hide the thumbnail instead

      --dry-run
          Don't write: print the change as a unified diff

      --json
          Print one JSON object: the edits made, new / changed / removed statements, and diagnostics (with --dry-run, the diff too)

      --live
          Work on the running editor's buffer (unsaved edits included) instead of the file: an edit becomes one undo step labelled "external: …" there (or with the --as name)

      --session <PID|FILE>
          With --live: the editor, by pid or file (default: the one with FILE open)

      --as <NAME>
          With --live: who the edit is from, shown in the editor's undo label and event log (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline graph export

```text
Export an output, or with --off make it preview-only (#[export(false)])

Usage: isoline graph export [OPTIONS] <FILE> <NODE>

Arguments:
  <FILE>
          The graph file (.isoline); with --live, the editor that has it open

  <NODE>
          The `out` to export

Options:
      --off
          Make it preview-only: build, F5 and Export skip it

      --dry-run
          Don't write: print the change as a unified diff

      --json
          Print one JSON object: the edits made, new / changed / removed statements, and diagnostics (with --dry-run, the diff too)

      --live
          Work on the running editor's buffer (unsaved edits included) instead of the file: an edit becomes one undo step labelled "external: …" there (or with the --as name)

      --session <PID|FILE>
          With --live: the editor, by pid or file (default: the one with FILE open)

      --as <NAME>
          With --live: who the edit is from, shown in the editor's undo label and event log (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline graph size

```text
Give an output its own export size (#[size(W, H)]); --off goes back to the bake size

Usage: isoline graph size [OPTIONS] <FILE> <NODE> [SIZE]

Arguments:
  <FILE>
          The graph file (.isoline); with --live, the editor that has it open

  <NODE>
          The `out` to size

  [SIZE]
          N or WxH

Options:
      --off
          Use the bake size instead

      --dry-run
          Don't write: print the change as a unified diff

      --json
          Print one JSON object: the edits made, new / changed / removed statements, and diagnostics (with --dry-run, the diff too)

      --live
          Work on the running editor's buffer (unsaved edits included) instead of the file: an edit becomes one undo step labelled "external: …" there (or with the --as name)

      --session <PID|FILE>
          With --live: the editor, by pid or file (default: the one with FILE open)

      --as <NAME>
          With --live: who the edit is from, shown in the editor's undo label and event log (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline graph apply

```text
Apply a list of edits, all or nothing: inline JSON, a JSON file, or `-` for stdin

Usage: isoline graph apply [OPTIONS] <FILE> <EDITS>

Arguments:
  <FILE>
          The graph file (.isoline); with --live, the editor that has it open

  <EDITS>
          The edits: a JSON list (or {"edits": [...]}) written inline, the path of a file holding one, or `-` for stdin. Each edit is an object with "op" and the subcommand's arguments by name: {"op": "set", "to": "n.freq", "value": 8}, {"op": "wire", "from": "a", "to": "b.x"}, {"op": "set-code", "node": "a", "code": "…"}

Options:
      --dry-run
          Don't write: print the change as a unified diff

      --json
          Print one JSON object: the edits made, new / changed / removed statements, and diagnostics (with --dry-run, the diff too)

      --live
          Work on the running editor's buffer (unsaved edits included) instead of the file: an edit becomes one undo step labelled "external: …" there (or with the --as name)

      --session <PID|FILE>
          With --live: the editor, by pid or file (default: the one with FILE open)

      --as <NAME>
          With --live: who the edit is from, shown in the editor's undo label and event log (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline session

```text
Drive the running editor from outside (a script, an agent, …): see what the user sees, point things out, drive the view (graph … --live edits)

Usage: isoline session <COMMAND>

Commands:
  ls         The running editors: pid, file, dirty flag, what external programs may do
  state      What the user sees: file, mode, focus, selection, cursor, view, preview, diagnostics, the last preview bake (where its time went, the GPU and its health), and the change counter
  events     The events after change counter N (selection, edit, mode, focus, saved, reloaded, …); --wait long-polls for the next one
  select     Select nodes on the canvas
  focus      Select a node and frame it
  frame      Frame every node, or the selection
  open       Open a node's code editor
  preview    Show an output in the preview pane
  cursor     Move the code cursor to LINE[:COL] (1-based)
  mode       Switch the editor to NORMAL or INSERT
  mark       Point something out: outline nodes, or underline code (`--code L1:C1-L2:C2`), in the session colour with `NAME: label`
  unmark     Remove a mark by id, or all of them
  gpu-reset  Reset the preview's GPU: drop its device and pipelines and re-bake on a new one (bakes turned slow, or the device was lost)
  toast      Show a short message in the editor, as `NAME: text`
  save       Save the editor's buffer to its file, as the user's save does (formatted when it parses). Refused when external access is read-only or off, when the buffer has no file, or when the file changed on disk
  snapshot   Save a PNG of the preview, the canvas pane, or a node's thumbnail. It first waits (up to --wait) for the preview bake of the latest edit; the answer's `stale` says whether the image is older than the buffer
  help       Print this message or the help of the given subcommand(s)

Options:
  -h, --help
          Print help
```

## isoline session ls

```text
The running editors: pid, file, dirty flag, what external programs may do

Usage: isoline session ls [OPTIONS]

Options:
      --json


  -h, --help
          Print help
```

## isoline session state

```text
What the user sees: file, mode, focus, selection, cursor, view, preview, diagnostics, the last preview bake (where its time went, the GPU and its health), and the change counter

Usage: isoline session state [OPTIONS]

Options:
      --session <PID|FILE>
          The editor: its pid, or the file it has open (default: the only one, else the one with the file of the last --live edit)

      --json
          Print the editor's response as one JSON object

      --as <NAME>
          Who the request is from, in the editor's events, marks and toasts (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline session events

```text
The events after change counter N (selection, edit, mode, focus, saved, reloaded, …); --wait long-polls for the next one

Usage: isoline session events [OPTIONS]

Options:
      --since <SINCE>
          Events after this counter (`state` and every answer give it)

          [default: 0]

      --wait <SECS>
          Wait up to SECS for an event when there is none yet (max 60; over MCP, 30)

      --session <PID|FILE>
          The editor: its pid, or the file it has open (default: the only one, else the one with the file of the last --live edit)

      --json
          Print the editor's response as one JSON object

      --as <NAME>
          Who the request is from, in the editor's events, marks and toasts (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline session select

```text
Select nodes on the canvas

Usage: isoline session select [OPTIONS] <NAMES>...

Arguments:
  <NAMES>...
          The nodes: NAME, KIND:NAME (`out:height`) or uv@CONSUMER

Options:
      --session <PID|FILE>
          The editor: its pid, or the file it has open (default: the only one, else the one with the file of the last --live edit)

      --json
          Print the editor's response as one JSON object

      --as <NAME>
          Who the request is from, in the editor's events, marks and toasts (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline session focus

```text
Select a node and frame it

Usage: isoline session focus [OPTIONS] <NAME>

Arguments:
  <NAME>
          The node: NAME, KIND:NAME (`out:height`) or uv@CONSUMER

Options:
      --session <PID|FILE>
          The editor: its pid, or the file it has open (default: the only one, else the one with the file of the last --live edit)

      --json
          Print the editor's response as one JSON object

      --as <NAME>
          Who the request is from, in the editor's events, marks and toasts (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline session frame

```text
Frame every node, or the selection

Usage: isoline session frame [OPTIONS] [WHAT]

Arguments:
  [WHAT]
          What to frame: every node, or the selected ones

          [default: all]
          [possible values: all, selection]

Options:
      --session <PID|FILE>
          The editor: its pid, or the file it has open (default: the only one, else the one with the file of the last --live edit)

      --json
          Print the editor's response as one JSON object

      --as <NAME>
          Who the request is from, in the editor's events, marks and toasts (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline session open

```text
Open a node's code editor

Usage: isoline session open [OPTIONS] <NAME>

Arguments:
  <NAME>
          The node whose code to open

Options:
      --session <PID|FILE>
          The editor: its pid, or the file it has open (default: the only one, else the one with the file of the last --live edit)

      --json
          Print the editor's response as one JSON object

      --as <NAME>
          Who the request is from, in the editor's events, marks and toasts (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline session preview

```text
Show an output in the preview pane

Usage: isoline session preview [OPTIONS] <OUTPUT>

Arguments:
  <OUTPUT>
          The output's name (an `out` of the graph)

Options:
      --session <PID|FILE>
          The editor: its pid, or the file it has open (default: the only one, else the one with the file of the last --live edit)

      --json
          Print the editor's response as one JSON object

      --as <NAME>
          Who the request is from, in the editor's events, marks and toasts (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline session cursor

```text
Move the code cursor to LINE[:COL] (1-based)

Usage: isoline session cursor [OPTIONS] <LINE[:COL]>

Arguments:
  <LINE[:COL]>
          Where: LINE or LINE:COL, 1-based (`12`, `12:5`)

Options:
      --session <PID|FILE>
          The editor: its pid, or the file it has open (default: the only one, else the one with the file of the last --live edit)

      --json
          Print the editor's response as one JSON object

      --as <NAME>
          Who the request is from, in the editor's events, marks and toasts (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline session mode

```text
Switch the editor to NORMAL or INSERT

Usage: isoline session mode [OPTIONS] <MODE>

Arguments:
  <MODE>
          The mode to switch to

          [possible values: normal, insert]

Options:
      --session <PID|FILE>
          The editor: its pid, or the file it has open (default: the only one, else the one with the file of the last --live edit)

      --json
          Print the editor's response as one JSON object

      --as <NAME>
          Who the request is from, in the editor's events, marks and toasts (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline session mark

```text
Point something out: outline nodes, or underline code (`--code L1:C1-L2:C2`), in the session colour with `NAME: label`

Usage: isoline session mark [OPTIONS] [NAMES]...

Arguments:
  [NAMES]...
          The nodes to outline (or give --code instead)

Options:
      --code <L1:C1-L2:C2>
          A code range instead of nodes: L1:C1-L2:C2 (1-based, end exclusive)

      --label <LABEL>
          The text shown with the mark, after `NAME: `

          [default: ""]

      --ttl <SECS>
          Remove the mark after SECS

      --session <PID|FILE>
          The editor: its pid, or the file it has open (default: the only one, else the one with the file of the last --live edit)

      --json
          Print the editor's response as one JSON object

      --as <NAME>
          Who the request is from, in the editor's events, marks and toasts (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline session unmark

```text
Remove a mark by id, or all of them

Usage: isoline session unmark [OPTIONS] [ID]

Arguments:
  [ID]
          The mark's id (as `mark` returned it), or `all`

          [default: all]

Options:
      --session <PID|FILE>
          The editor: its pid, or the file it has open (default: the only one, else the one with the file of the last --live edit)

      --json
          Print the editor's response as one JSON object

      --as <NAME>
          Who the request is from, in the editor's events, marks and toasts (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline session gpu-reset

```text
Reset the preview's GPU: drop its device and pipelines and re-bake on a new one (bakes turned slow, or the device was lost)

Usage: isoline session gpu-reset [OPTIONS]

Options:
      --session <PID|FILE>
          The editor: its pid, or the file it has open (default: the only one, else the one with the file of the last --live edit)

      --json
          Print the editor's response as one JSON object

      --as <NAME>
          Who the request is from, in the editor's events, marks and toasts (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline session toast

```text
Show a short message in the editor, as `NAME: text`

Usage: isoline session toast [OPTIONS] <TEXT>

Arguments:
  <TEXT>
          The message

Options:
      --session <PID|FILE>
          The editor: its pid, or the file it has open (default: the only one, else the one with the file of the last --live edit)

      --json
          Print the editor's response as one JSON object

      --as <NAME>
          Who the request is from, in the editor's events, marks and toasts (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline session save

```text
Save the editor's buffer to its file, as the user's save does (formatted when it parses). Refused when external access is read-only or off, when the buffer has no file, or when the file changed on disk

Usage: isoline session save [OPTIONS]

Options:
      --session <PID|FILE>
          The editor: its pid, or the file it has open (default: the only one, else the one with the file of the last --live edit)

      --json
          Print the editor's response as one JSON object

      --as <NAME>
          Who the request is from, in the editor's events, marks and toasts (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline session snapshot

```text
Save a PNG of the preview, the canvas pane, or a node's thumbnail. It first waits (up to --wait) for the preview bake of the latest edit; the answer's `stale` says whether the image is older than the buffer

Usage: isoline session snapshot [OPTIONS] <WHAT> [NAME]

Arguments:
  <WHAT>
          What to capture: the preview pane, the canvas pane, or one node's thumbnail (give its NAME)

          [possible values: preview, canvas, node]

  [NAME]
          The node, for `node`

Options:
      --out <OUT>
          Where to write it (default: a temp file, printed)

      --wait <SECS>
          Wait up to SECS for the bake of the latest edit (0: take what is shown now; max 60)

          [default: 30]

      --session <PID|FILE>
          The editor: its pid, or the file it has open (default: the only one, else the one with the file of the last --live edit)

      --json
          Print the editor's response as one JSON object

      --as <NAME>
          Who the request is from, in the editor's events, marks and toasts (1-32 printable characters; default: external)

  -h, --help
          Print help
```

## isoline lsp

```text
Run the language server on stdin/stdout (for VS Code, Neovim, Zed, …)

Usage: isoline lsp

Options:
  -h, --help
          Print help
```

## isoline init

```text
Write an isoline.toml and an example graph

Usage: isoline init [DIR]

Arguments:
  [DIR]
          Directory to initialise

          [default: .]

Options:
  -h, --help
          Print help
```

## isoline mcp

```text
Serve the commands above to an MCP client (Claude Code, Claude Desktop, …) over stdin/stdout, and the running editor through them

Usage: isoline mcp

Options:
  -h, --help
          Print help
```

## isoline edit

```text
Launch the editor (the separate `isoline-editor` binary)

Usage: isoline edit [FILE]

Arguments:
  [FILE]
          Graph to open

Options:
  -h, --help
          Print help
```

## isoline self-update

```text
Reinstall isoline from a clone of the repository, even while `isoline mcp`, `isoline lsp` or the editor runs: move the installed binaries aside, then `cargo install` them again

Usage: isoline self-update [OPTIONS] [-- <CARGO_ARGS>...]

Arguments:
  [CARGO_ARGS]...
          More arguments for `cargo install` (`--locked`, `--debug`, …)

Options:
      --from <REPO>
          The repository to install from

          [default: .]

      --no-editor
          Install only `isoline`, not `isoline-editor`

  -h, --help
          Print help
```
