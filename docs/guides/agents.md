# Scripts and agents

A script or an AI agent can work with isoline graphs in three ways, all built on the
same commands:

- **`isoline graph`** reads and edits a graph file the way the editor's canvas does,
  without the GUI and without rewriting text by hand.
- **`isoline session`** and **`--live`** work alongside a person in the running
  editor: see what they see, point things out, and edit the open buffer.
- **`isoline mcp`** serves those commands to an MCP client, such as Claude Code or
  Claude Desktop.

The JSON formats are specified in [Session protocol](../reference/session-protocol.md).

## Edit a graph file

`isoline graph` runs the editor's own edit code, so a script never has to write
`.isoline` text itself. Every edit writes formatted text that compiles with no more
errors than before, or writes nothing and exits 1 with the reason.

A loop for an agent:

```console
# 1. inspect: nodes, input rows (wired / value / default), wires, diagnostics
$ isoline graph show bricks.isoline --json
$ isoline graph node bricks.isoline mask --json      # one node: code, span, help
$ isoline graph deps bricks.isoline out:albedo --depth 2
$ isoline graph doc bricks.isoline worley            # what the editor's hover shows

# 2. edit: preview the change as a diff, then make it
$ isoline graph add bricks.isoline fbm --name detail --dry-run
$ isoline graph add bricks.isoline fbm --name detail   # writes `fbm(uv)`: defaults are left out
$ isoline graph add bricks.isoline invert --from mask  # a float, into invert's float input
$ isoline graph set bricks.isoline detail.octaves 6
$ isoline graph set bricks.isoline detail.freq 'k * 2'   # or an expression
$ isoline graph set-code bricks.isoline height 'mask * (0.8 + 0.2 * detail)'
$ isoline graph wire bricks.isoline detail out:height
$ isoline graph apply bricks.isoline edits.json      # several edits, all or nothing
$ isoline graph apply bricks.isoline '[{"op": "set", "to": "mask.soft", "value": 0.01}]'

# 3. check
$ isoline check bricks.isoline --message-format json

# 4. bake any node, not only outputs, and 5. look at the PNG
$ isoline build bricks.isoline --only detail,mask --size 512 --out out/
$ open out/bricks_detail.png
```

### Naming nodes and ports

- A node is named as in the text: `mask`, `height`.
- When a `let` and an `out` share a name, a bare name means the `let`; `out:height`
  means the `out`.
- A node's own `uv` node is `uv@NODE` (`uv@height`).
- A port is `NODE.PORT`: an input row by the label the canvas shows (a call's
  parameter, a block input, an expression's name or literal operand `#1`, `#2`, …),
  or an output by its name. An expression's row can also be named by its place
  (`#1`, `#2`, …), which tells apart two uses of one name (`x * x`: `NODE.#1`,
  `NODE.#2`). A place never matches a name, so a port is never ambiguous.

### Queries

| Command | Prints |
|---|---|
| `graph show FILE` | every node, wire, `fn` and diagnostic |
| `graph text FILE` | the source text (with `--live`, the editor's buffer and its `revision`) |
| `graph node FILE NODE` | one node, with its code, span, help, dependencies and users |
| `graph deps FILE NODE [--depth N]` | the nodes upstream, breadth first |
| `graph users FILE NODE [--depth N]` | the nodes downstream |
| `graph doc FILE NAME` | the editor's hover help for a node, `fn`, builtin or implicit value |
| `nodes [--search TEXT] [--category C]` | the builtins, or those whose name or doc contains TEXT |

### Edits

Each edit is one canvas action. The arguments are named as the fields of an
[edit list](../reference/session-protocol.md#edit-lists) entry: `to` is the input
being set or wired into, `from` the source, `node` the node acted on.

| Command | Canvas action |
|---|---|
| `add FILE ENTRY [--name N] [--at X,Y] [--from NODE[.OUT]]` | add from the palette: an entry by its listed name (`fbm`, `empty block`, `param float`, `out`, `multiply`, a `fn`) or a quick expression (`'(_ + 7) / 4'`). Without `--at` it goes in free space right of `--from`, or right of the graph. Only required inputs are written; an input left at its default stays out of the text. `--from` goes into the first input that takes its type as it is; when only a converting one fits (a float into `vec2 p`), the edit says so in a warning. Without `--name`, the node is named after the entry, with `_1`, `_2`, … when that name is taken or is a builtin's (`invert_1`). |
| `rm FILE NODE…` | delete; readers get a literal or default. `uv@C` deletes a `uv` node. |
| `rename FILE NODE TO` | rename, updating every reference |
| `mv FILE NODE X,Y` | move, snapped to the grid |
| `wire FILE FROM[.OUT] TO[.INPUT]` | drop a wire on an input row, or on a plain node's body. `uv`, `texel`, `pi` or `tau` as FROM gives TO its own node. |
| `unwire FILE TO[.INPUT] [--from FROM]` | remove a wire; the input reverts as on the canvas |
| `set FILE TO.INPUT VALUE` | set an inline value: a number, `x, y` or `vec2(x, y)`, or a colour, checked as the widget checks it; or an expression (`k * 2`, `fbm(uv)`), which wires what it names |
| `set-code FILE NODE CODE` | edit a node's code, as its node editor does: CODE is a whole statement (`let a = …`, `block b(…) { … }`), or for a `let`, `out`, `param` or `pass` just the expression after `=` |
| `dup FILE NODE` | duplicate |
| `promote FILE NODE` / `inline FILE NODE` | promote a `let` to a block / inline a block |
| `materialise FILE NODE` / `dematerialise FILE NODE` | turn a `let` into a `pass` / a `pass` into a plain `let` |
| `collapse FILE NODE [--off]` | set or clear `#[collapsed]` |
| `preview FILE NODE [--output O] [--off]` | set or clear `#[preview]` |
| `export FILE OUT [--off]` | export an `out`, or make it preview-only (`#[export(false)]`) |
| `size FILE OUT N\|WxH` / `size FILE OUT --off` | give an `out` its own export size (`#[size(W, H)]`), or back to the bake size |
| `apply FILE EDITS` | several edits in order, all or nothing: EDITS is the JSON list itself, a file holding it, or `-` for stdin |

- `--dry-run` prints a unified diff instead of writing.
- `--json` prints one JSON object per command: the result, or
  `{"ok": false, "type": "error", "message", …}`. A refused edit has `code`:
  `not_found` when a node, input, output or palette entry does not exist (the
  message suggests close names: `voronoi` → `worley`), else `refused`.
- Exit codes: 1 when an edit is refused, 2 for a usage error (such as an unknown
  node in a query), 3 when the file can't be read or written.
- The editor remembers, for one session, the literal a wire replaced, and puts it
  back when you unwire. Each `graph` command starts fresh, so unwiring reverts to the
  default.

## Drive the running editor

While a person has the editor open, an external program (a script, an agent, a file
watcher, a test harness) can see what they see, point things out and edit the open
buffer live. The editor listens on a local named pipe (a Unix socket on Linux and
macOS), never on the network, and every request carries a token from a session file
that only the user can read.

```console
$ isoline session ls                                  # running editors
$ isoline session state --json                        # file, mode, focus, selection, cursor, view, diagnostics, bake
$ isoline session events --since 12 --wait 30         # what changed since event 12 (waits for news)
$ isoline session focus mask                          # select and frame a node
$ isoline session mark mask --label "this blurs the edge" --ttl 60
$ isoline session mark --code 12:5-12:30 --label "typo"
$ isoline graph set bricks.isoline mask.soft 0.02 --live   # edit the buffer, not the file
$ isoline graph text bricks.isoline --live            # the buffer's text
$ isoline check --live --seams                        # check the buffer, tiling too
$ isoline session save --as claude                    # save the buffer to its file
$ isoline session snapshot preview --out preview.png
$ isoline session toast "softened the mask" --as claude   # shows "claude: softened the mask"
$ isoline session gpu-reset                           # a new GPU device for the preview
```

- A command picks its editor with `--session PID|FILE`; else, for `graph … --live`,
  the editor that has FILE open; else the only one running; else, with several
  running, the one that has the file of the last `--live` edit open. When none does,
  the error lists each editor with its `--session` value. MCP `session_*` tools follow
  the same rule (their `session` argument is `--session`).
- Nodes are named as in `isoline graph`.
- `state`'s `bake` object describes the last preview bake (backend, time, where the
  time went, passes run and cached, the GPU adapter and its health), so an agent can
  report why a bake is slow. The status bar's bake time shows the same on hover.
- The editor answers while it is minimized or hidden behind another window (a
  full-screen game, say). Only `snapshot canvas` needs the window on screen; it
  fails with a clear message while the editor is minimized.
- With external access off, every command says so ("external access is off in the
  editor; turn it on in the status bar") rather than that no editor runs.

### Live edits

`graph <edit> … --live` and `graph apply … --live` edit the editor's buffer instead of
the file. A live edit is checked like any `graph` edit (it must compile) and becomes
one undo step labelled `external: …`. While the user is typing, an edit that touches
the lines they are on is refused with `conflict`; edits elsewhere go through, and the
user's cursor stays on their text. `graph` queries with `--live` read the buffer,
`--dry-run --live` prints the diff against it, and `check --live` checks it (with
`--seams`, its tiling) without saving.

`session save` saves the buffer to its file as the user's save does (formatted when
it parses). It is refused when external access is read-only or off, when the buffer
has no file yet (`no_file`), and when the file changed on disk since the editor read
it (`conflict`): the user decides which to keep.

### Is the preview up to date?

Each change of the buffer makes a new **generation**, and the preview bakes it in the
background. On a large graph a shader compile can take 20 s or more, so the preview
can lag behind the last edit.

- A live edit answers with the `revision` and the `generation` it makes.
- `session snapshot` waits (up to `--wait`, 30 s by default, at most 60) for the bake
  of the current generation, then answers with `generation` (the image's),
  `current_generation`, `stale` and `baking`. `stale: true` means the image is older
  than the buffer: the bake is still running, or `why` says why none is coming (the
  graph does not compile, the bake failed or was cancelled). `--wait 0` takes the
  image shown now.
- `state` has `generation`, `stale` and `baking` too, so you can poll it instead.
- Setting a number or colour (`graph set`, `graph set-code` on a value) bakes in
  milliseconds on the GPU: it only rewrites a uniform. A structural edit (`octaves`, a
  `seed`, a tiled `freq`, a new node or wire) compiles a new shader first, which can
  take seconds on a big graph; meanwhile `compiling` is `true` in the snapshot and
  `{generation, seconds}` in `state` ([which edits recompile](editor.md#the-preview)).

### Saying who you are: `--as`

Every `session` command, and `graph … --live` edits, take `--as NAME`, which puts a
name in place of `external`: `--as claude` labels the undo step `claude: set
mask.soft`, and shows in the mark, the toast and the event log. The selection, mode
and focus events a command causes carry it too, so `session select k --as claude`
logs a `selection` by `claude`; what the person does is logged as `user`, and their
own edits carry their undo label (`moved mask`, `typing`). A name is 1 to 32
printable characters, not all spaces, and not `user`. It is only a label: the token
is the only access check.

### The user stays in control

The status bar shows `external: edits` (with a dot while a program has spoken in the
last 30 seconds). Clicking it cycles **allow edits** → **read-only** → **off**, for
every caller. Read-only lets programs look (`state`, `events`, `text`, `snapshot`)
but not change anything, save included; off closes the endpoint and removes the
session file.
Marks are drawn on the canvas and in the code pane with the caller's name; toasts
show at the bottom right for 5 seconds.

## MCP clients

`isoline mcp` serves the same commands to an MCP client over stdin/stdout. It has no
logic of its own: each tool is one command, with an input schema derived from that
command's arguments, and it returns the command's JSON output (as text and as
structured content). Relative paths are relative to the folder the client starts it
in (for Claude Code, the project). There is no network transport.

- **Tools:** `check` (with `live` for the editor's buffer), `build`, `fmt`, `nodes`
  (with `search` and `category`); `graph_show`, `graph_text`, `graph_node`,
  `graph_deps`, `graph_users`, `graph_doc` and every edit (`graph_add`, `graph_set`,
  `graph_set_code`, `graph_wire`, …, `graph_apply`), with `dry_run` and `live`; and
  the session commands `session_ls`, `session_state`, `session_events`,
  `session_select`, `session_focus`, `session_frame`, `session_open`,
  `session_preview`, `session_cursor`, `session_mode`, `session_mark`,
  `session_unmark`, `session_toast`, `session_save`, `session_snapshot` and
  `session_gpu_reset`.
- **Arguments** are named after the flags (`dry_run`, `param`, `as`) and
  positionals, and every one is described in the schema. The `graph` tools use the
  edit-list names (`graph_set` takes `to` and `value`, `graph_wire` `from` and `to`,
  `graph_rename` `node` and `to`); the older names `dst`, `src`, `new`, `name` and
  `names` are accepted too. An unknown argument is a `usage` error that lists the
  tool's arguments.
- **Edit and read code:** `graph_set_code` replaces a node's code or expression and
  `graph_set` takes an expression; `graph_text` (with `live`) reads the source.
  `graph_apply` takes `edits` as an inline array of edit objects:
  `{"file": "g.isoline", "edits": [{"op": "set", "to": "n.freq", "value": 8}]}`.
- **Who is asking:** every `session_*` tool and live edit carries the client's name
  from the MCP handshake (made into a valid `--as` name), so the editor shows, for
  example, `claude-code: set mask.soft`, and the event log says who selected what.
  An `as` argument overrides it.
- **Results:** a failed command is a tool error whose structured content is
  `{"ok": false, "code", "message", "exit_code", "output"}`; `code` is `not_found`
  for a node, input or palette entry that does not exist. `session_snapshot` also
  returns the PNG as an image, after waiting for the bake of the latest edit (`wait`,
  30 s by default); check its `stale`. `session_events` waits at most 30 s over MCP
  (60 s from the CLI).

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

### Reinstalling while it runs

Each client session that registered `isoline mcp` keeps one running. On Windows a
running `.exe` cannot be overwritten, so `cargo install` fails with `Access is
denied. (os error 5)`. Update with `scripts\install.ps1` (or `isoline self-update
--from PATH`) instead: it renames the running binary aside before it installs
([Getting started](../getting-started.md#update)).

The server keeps running the old binary. When it sees a new one on disk, every
tool result says so from then on: its structured content has a `stale_binary`
field, `{"path", "message"}`, and its content an extra text block with the same
message. Reconnect the server to use the new version: in Claude Code, run `/mcp`,
choose isoline and reconnect. The server does not exit by itself, because a client
might not start it again.
