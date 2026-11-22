# isoline for VS Code

A minimal extension for `.isoline` graphs:

- **Highlighting** from a TextMate grammar: keywords, types, numbers, colour literals
  (`#ffcd75`), strings, `#[...]` attributes and comments.
- **Brackets and comments**: matching, auto-closing, and `Ctrl+/` toggling `//` lines.
- **Everything else** comes from the language server, `isoline lsp`:
  - diagnostics as you type
  - completion and signature help
  - hover docs
  - go to definition and find references
  - rename
  - formatting (`isoline fmt`)
  - colour swatches with a picker (a colour constructor such as `rgb8(255, 136, 0)` or
    `hsv(…)` is written back in its own form)
  - the outline (document symbols)

It isn't published. To run it from this folder:

1. Install the `isoline` binary (`cargo install --path crates/isoline-cli` from the repo
   root), or set `isoline.server.path` to it.
2. Install the client library and build: `npm install`, then `npm run compile`.
3. Open this folder in VS Code and press `F5`, which starts an Extension Development Host
   with the extension loaded. Or package it with `npx @vscode/vsce package` and install
   the `.vsix` file.

## Settings

| Setting | Default | |
|---|---|---|
| `isoline.server.path` | `isoline` | The binary that runs `isoline lsp`: a path, or a name on PATH. |

The command **isoline: Restart Language Server** restarts it, for example after you
rebuild the binary.

## Other editors

`isoline lsp` speaks the standard Language Server Protocol over stdin/stdout. Any
editor with an LSP client can use it. For example, in Neovim:

```lua
vim.filetype.add({ extension = { isoline = "isoline" } })
vim.lsp.config("isoline", { cmd = { "isoline", "lsp" }, filetypes = { "isoline" } })
vim.lsp.enable("isoline")
```
