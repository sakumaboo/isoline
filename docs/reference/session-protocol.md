# Session protocol

This page specifies the JSON that `isoline graph`, the live session and `isoline mcp`
read and write. [Scripts and agents](../guides/agents.md) shows how to use them.

## `isoline graph` output

With `--json`, every `graph` command prints one JSON object on stdout with
`"schema": 1`. A change that removes or renames a field bumps `schema`; new fields
may appear without a bump.

### Queries

| Command | Result fields |
|---|---|
| `graph show FILE` | `nodes`, `wires`, `fns`, `diagnostics` |
| `graph node FILE NAME` | one node as in `nodes`, plus `code`, `span`, `help`, `deps`, `users` |
| `graph deps FILE NAME [--depth N]`, `graph users …` | `nodes`: `[{name, kind, depth}]`, breadth first, upstream or downstream |
| `graph doc FILE NAME` | `found` (`node`, `fn`, `builtin` or `implicit`) and `text`, the editor's hover help |

A node:

```json
{"name": "mask", "kind": "block", "subtitle": "", "form": "block",
 "pos": [600, 80], "collapsed": false, "preview": true, "error": false,
 "doc": "…", "color": "#rrggbbaa", "op": "worley",
 "inputs": [{"name": "d", "type": "sdf",
             "binding": {"kind": "wire", "from": ["shape.s"]}},
            {"name": "soft", "type": "float",
             "binding": {"kind": "value", "text": "0.004", "from": []}}],
 "outputs": [{"name": "m", "type": "float"}],
 "instance": {"of": "uv", "consumer": "height", "offset": [-160, 0], "written": true},
 "broken": {"text": "…", "message": "…"}}
```

- `kind`: the statement keyword (`param`, `let`, `out`, `pass`, `block`), `uv` or
  `texel` for an implicit value's node, or `error` for a statement that does not
  parse (with `broken`).
- `form`: `compact`, `block`, `call` or `expr`.
- `preview`: `null`, `true`, or the output that `#[preview(o)]` names.
- `binding.kind`: `wire`, `value` (a literal or expression written there), `default`
  (an omitted call argument), `expr` (a read-only chip; `from` lists the names it
  reads) or `none`.
- `op`, `doc`, `color`, `instance` and `broken` appear only when they apply. `type` is
  `null` when the checker does not know it.

A wire is `{from, output, to, input, secondary}`. Diagnostics are the objects that
`isoline check --message-format json` prints.

### Edit results

```text
{"schema": 1, "ok": true, "file", "written", "edits": [{op, label, note}],
 "new", "changed", "removed", "diagnostics"}
```

`label` is the editor's undo label (`connected gap → mask.soft`). `new`, `changed` and
`removed` are statement names (`out:NAME` for an `out`). With `--dry-run` the result
also has `diff`.

Errors are `{"schema": 1, "ok": false, "type": "error", "message", …}`, with `edit` (0-based),
`op` and `code` for a refused edit, and `diagnostics` for a result that would not compile.
`code` is `not_found` when a node, input, output or palette entry the edit names does
not exist, else `refused`. The live `edit` command uses the same codes.

### Edit lists

`graph apply FILE EDITS` reads a JSON list of edits, or `{"edits": […]}`: EDITS is the
JSON itself (text starting with `[` or `{`), a file holding it, or `-` for stdin.
Each edit is an object with `op` and the command's arguments by name, applied to the
result of the one before. If any edit fails, or the result would not compile,
nothing is written and the error names the edit.

A field the op does not take is an error that lists the ones it does. The names the
`graph` commands used to give their arguments are accepted as well: `dst` for `to`,
`src` for `from`, `name` for `node`, `new` for `rename`'s `to`, and `names` for
`rm`'s `nodes`. `set_code` and `code` are other names for `set-code`.

```json
[{"op": "add", "entry": "fbm", "name": "detail", "at": [880, 400], "from": "mask"},
 {"op": "rename", "node": "mask", "to": "cutout"},
 {"op": "wire", "from": "gap", "to": "cutout.soft"},
 {"op": "unwire", "to": "cutout.soft", "from": "gap"},
 {"op": "set", "to": "detail.octaves", "value": "6"},
 {"op": "set", "to": "detail.freq", "value": "k * 2"},
 {"op": "set-code", "node": "height", "code": "mask * (0.8 + 0.2 * detail)"},
 {"op": "mv", "node": "detail", "at": [880, 520]},
 {"op": "rm", "nodes": ["detail"]},
 {"op": "dup", "node": "shape"}, {"op": "promote", "node": "height"},
 {"op": "inline", "node": "height"},
 {"op": "collapse", "node": "shape", "on": true},
 {"op": "preview", "node": "shape", "output": "s", "on": false},
 {"op": "export", "node": "orm", "on": false},
 {"op": "size", "node": "albedo", "size": "2048x1024"},
 {"op": "size", "node": "normal", "on": false}]
```

`export` makes an `out` preview-only with `"on": false`; `size` takes `"WxH"`,
`[W, H]` or `N`, and `"on": false` goes back to the bake size.

## The live session

### Transport

Each running `isoline-editor` listens on a local endpoint only: a named pipe on
Windows, a Unix socket elsewhere. There is no network listener. It writes a session
file `<pid>.json`, `{"protocol", "pid", "file", "endpoint", "token", "started"}`, into
a per-user folder:

- Windows: `%LOCALAPPDATA%\isoline\sessions`;
- elsewhere: `$XDG_RUNTIME_DIR/isoline`, else `~/.local/state/isoline/sessions`
  (folder mode `0700`, files `0600`);
- `ISOLINE_SESSION_DIR` overrides both.

The token is 128 random bits from the operating system, and every request carries
it (compared in constant time). Closing the editor, or turning external access off,
removes the file; `isoline session ls` removes the files of editors that died.

While external access is off, the editor leaves `<pid>.off`, `{"pid", "file"}`, and
holds the lock file `<pid>.off.lock` locked. They have no endpoint and no token;
they only let the CLI answer "external access is off in the editor; turn it on in
the status bar" (error code `access_off`) instead of "no running editor", and list
the editor in `session ls` as `off`. A marker whose lock is free belonged to an
editor that died, and is removed.

The editor serves requests between frames, and also while its window is minimized
or covered, when it draws nothing.

### Requests and responses

One request per connection, one line of JSON each way:

```text
→ {"v": 1, "token": "…", "cmd": "state", "args": {…}, "as": "claude"}
← {"v": 1, "ok": true, …fields}
← {"v": 1, "ok": false, "error": {"code": "…", "message": "…", …}}
```

- `"as"` is optional: who the request is from, on any command. It names the undo
  step of an `edit` (`claude: set mask.soft`), a `mark`'s `actor`, a `toast`, and the
  `actor` of the events the request causes (`edit`, `mark`, `toast`, `selection`,
  `mode`, `focus`); without it they say `external`. A name is 1 to 32 printable characters:
  no control characters, no invisible formatting characters, not all spaces, and not
  `user`. A bad name is refused with `usage`. It is a label only; the token is the
  only access check.
- `"v"` changes only for a change that would break a client or an editor speaking the
  same number. New optional fields keep it at 1.

Error codes: `version` (another `"v"`), `token`, `bad_request`, `unknown_command`,
`usage` (bad arguments), `not_found` (no such node, output or mark), `permission`,
`refused` (an edit that fails or would not compile), `conflict` (the user is typing
there), `stale` (`revision` moved on), `busy` (the editor did not answer in 15 s, plus a
`snapshot`'s `wait`), `failed`. The CLI adds `no_session` and `access_off` when it
finds no editor to ask. The CLI exits 2 for `usage`, `not_found` and `unknown_command`, 3 when it
can't reach an editor, and 1 otherwise.

### Commands

| `cmd` | `args` | Answer |
|---|---|---|
| `hello` | | `pid`, `file`, `editor`, `protocol`, `permission`, `counter` |
| `state` | | `file`, `dirty`, `revision`, `generation`, `stale`, `baking` ([freshness](#freshness)), `counter`, `permission`, `mode` (`normal` / `insert`), `focus` (`canvas`, `code`, `node_editor`, `params`, `palette`, `command`, `help`), `selection` `{nodes, wire}`, `hover` `{node, input?, output?}`, `code` `{open, cursor {line, col}, selection {from, to, text}}`, `node_editors` `[{node, kind, paused}]`, `canvas` `{zoom, visible {x, y, w, h}, on_screen}`, `preview` `{output, outputs, exports, channel, tile, size, aspect, why}` (`size`: the preview's `[W, H]`; `aspect`: W / H; `exports`: `[{output, export, size}]`, each output's `#[export]` and own `#[size]` as `[W, H]` or `null` for the bake size) (`why`: ``no outputs: add `out NAME = …` `` for a graph with no `out`, else `null`), `diagnostics` `[{severity, code, message, line, col}]`, `marks`, `bake` (below; `null` before the first bake) |
| `events` | `since`, `wait` (seconds, at most 60; the MCP tool caps it at 30) | `counter`, `events` `[{id, kind, actor?, time, …}]` |
| `text` | | `text`, `file`, `revision`: the buffer, unsaved edits included |
| `select` | `nodes` | `selection` |
| `focus` | `node` | selects the node and frames it |
| `frame` | `what`: `all` or `selection` | |
| `open` | `node` | opens the node's editor |
| `preview` | `output` | shows that output in the preview |
| `cursor` | `line`, `col` (1-based) | `cursor` |
| `mode` | `mode`: `normal` or `insert` | |
| `mark` | `nodes`, or `code` `{from: [l, c], to: [l, c]}`; `label`, `ttl` (seconds) | `mark` `{id, label, actor, …}` |
| `unmark` | `id` (a number or `"all"`) | `removed` |
| `toast` | `text` | (shown as `NAME: text`) |
| `gpu-reset` | | `reset: "requested"`, `generation`: drops the preview's GPU device and bakes again on a new one |
| `snapshot` | `what`: `preview`, `canvas` or `node`; `node`; `out` (an absolute path); `wait` (seconds, at most 60; default 0, the CLI sends 30) | `path`, `width`, `height`, and the [freshness](#freshness) fields `revision`, `generation`, `current_generation`, `stale`, `baking`, `why`?, `waited` |
| `edit` | `edits` (an [edit list](#edit-lists)), `revision`? | `edits` `[{op, label, note}]`, `label`, `new`, `changed`, `removed`, `changed_text`, `diagnostics`, `revision`, `generation` (the one this edit makes: wait for it) |
| `save` | | `file`, `saved`: writes the buffer to its file as the user's save does; `no_file` when it has none, `conflict` when the file changed on disk |

Nodes are named as in `isoline graph`. `open`, `cursor` and `mode normal` are refused
while the user is typing, since they would take the keyboard. With read-only
permission, only `hello`, `state`, `events`, `text` and `snapshot` are answered;
everything else is `permission`.

### Events

Kinds: `selection`, `mode`, `focus`, `edit` (`actor` is `user`, the caller's `"as"`
name, or `external`; with `revision` and the undo `label`), `saved`, `reloaded` (the
file changed on disk; not an `edit`), `opened`, `mark` (`actor` as for `edit`),
`toast` (`actor`, `text`) and `permission`. The user's own edits carry their undo
step's label (`moved albedo_col`, `set detail.octaves = 6`, `typing`); an undo or redo
says `undone · …` or `redone · …`. `selection`, `mode` and `focus` events say who
changed them: `user`, or the caller's name for a change its request made. The
counter numbers them. The log keeps
the last 1000; an older `since` gets `"truncated": true` on its first event. `hello`
and `events` are answered at once, so a long poll never waits for the editor's next
frame.

### Freshness

Every change of the buffer (text or size) makes a new **generation**, and the
preview bakes it in the background; a bake can take seconds on a large graph.

- `generation`: the generation of the preview image; `null` before the first bake.
- `current_generation` (in `state`, `generation`): the buffer's, now. An `edit`
  answers with the one it makes.
- `stale`: the image is older than the buffer.
- `baking`: a newer bake is on its way.
- `compiling`: that bake waits for its GPU shader to compile, which a structural edit
  needs (most edits do not, [The preview](../guides/editor.md#the-preview)).
- `why`, when stale: the bake was still running when the wait ran out, or none is
  coming (the graph does not compile, the bake failed, or it was cancelled).
- `waited`: how long the snapshot waited, in seconds.

`snapshot` with `wait` holds its answer until the preview shows the current
generation, no bake is coming, or the wait runs out. It never fails for being stale:
it answers with the image it has and `stale: true`. The freshness is that of the
main preview bake; node thumbnails bake right after it.

`state` also has `compiling`: `null`, or `{generation, seconds}` while the newest
edit's bake waits for its GPU shader to compile, as the preview's `compiling… n s`
says. A snapshot that runs out of `wait` meanwhile says so in `why`.

### The `bake` object

`state`'s `bake` describes the last preview bake, as the status bar's bake-time
tooltip shows it:

- `backend` (`cpu` or `gpu`), `generation`, `ms` (the whole bake);
- `timing`, on the GPU: `open_ms` (opening the device, on the first bake and the
  first after a reset), `pipeline_ms`, `compile_ms` (a compile in the background
  counts in the bake that waited for it), `cache_hits`, `cache_misses`,
  `upload_ms`, `gpu_ms`, `readback_ms`, `other_ms` (the rest: buffers, encoding,
  validation, the pass cache), `submissions` and `total_ms` (the GPU bake alone). The
  `_ms` parts other than `compile_ms` and `total_ms` add up to `ms`;
- `passes` `{run, cached}`;
- `thumbs_ms`, the thumbnails' bake;
- `gpu` `{adapter, backend, device_type, driver, software, cached_pipelines, health,
  health_detail?, resets}`, where `health` is `ok`, `degraded` (uncaptured GPU
  errors) or `lost`;
- `slow`, the slow-bake hint's run (three or more GPU bakes in a row over 3 s each,
  compiles included), and `hint`, what the status line says then;
- `compile`, on a compile-bound GPU bake (at least 1 s compiling shaders, and four
  times the GPU time), what the status line says: `shader compile took 19.2 s`;
- `error`.

`ISOLINE_PROFILE=1` makes the editor log one line per bake to stderr with the same
fields.

## MCP

`isoline mcp` derives its tools from the CLI's command tree: one tool per leaf of
`check`, `build`, `fmt`, `nodes`, `graph` and `session`, named by its path
(`graph set` → `graph_set`, `session gpu-reset` → `session_gpu_reset`). `watch`,
`ir`, `lsp`, `mcp`, `init` and `edit` are left out.

- **Arguments.** Each argument becomes a property of the input schema: an option by
  its flag (`--dry-run` → `dry_run`, `--as` → `as`, `--param` → `param`), a
  positional by its name (`file`, `nodes`), unless a positional already has that
  name (`fmt --paths` → `path_mode`). A switch is a boolean, a repeatable or
  multi-value argument an array, a choice a string `enum`, a number `integer` or
  `number`. The help text is the description; every argument has one. The JSON
  switch (`--json`, `--message-format json`) is always on and not exposed, nor is
  `nodes --markdown`.
- **Edit lists.** `graph_apply`'s `edits` is an array of edit objects (or a string,
  as on the command line); `-` (stdin) is not available.
- **Aliases.** A property the tool does not have is renamed when it is a known alias
  of one it does: `dst` → `to`, `src` → `from`, `new` → `to`, `name` ↔ `node`,
  `names` ↔ `nodes`. Anything else is a `usage` error that lists the tool's
  properties.
- **Results.** Success returns the command's stdout as text, and as structured
  content: its JSON object, or `{"messages": […]}` when it printed several lines (as
  `build` and `check` of several files do). A non-zero exit is a tool error with
  `{"ok": false, "code", "message", "exit_code", "output"}`. `code` is the editor's
  or a refused edit's error code (`not_found`, `refused`, `conflict`, …), else the
  first error diagnostic's code (`E0201`), else `diagnostics`,
  `usage` or `io` for exit 1, 2 or 3. Bad arguments are `usage` errors with the
  parser's message; an unknown tool is a JSON-RPC `invalid_params` error.
  `session_snapshot` adds the PNG as image content. `session_events` waits at most
  30 s (the protocol allows 60), so a call answers within MCP clients' request
  timeouts.
- **`as`.** Commands that take `--as` (every `session` command but `ls`, and the
  `graph` edits) default it to the client's name
  (`clientInfo.name` from `initialize`, or the request's `_meta` client info), made
  valid: control and invisible characters become spaces, spaces collapse, the ends
  are trimmed and the name is cut to 32 characters. A name that is still invalid is
  dropped, and the caller is `external`. On `graph` edits it is passed only with
  `live`. An `as` argument overrides it.
