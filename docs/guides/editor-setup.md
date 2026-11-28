# Editor setup: VS Code, Neovim and the language server

You can edit `.isoline` files in your own text editor. `isoline lsp` is a language
server (LSP) on stdin/stdout, so any editor with an LSP client gets what isoline's
code pane has:

- diagnostics as you type;
- completion and signature help;
- hover docs;
- go to definition and find references;
- rename;
- formatting (`isoline fmt`);
- colour swatches with a picker: a colour call such as `rgb8(255, 136, 0)` is written
  back in its own form;
- the outline (document symbols).

Every answer comes from the same code the editor and the CLI use. Image inputs are
read relative to the document's folder, so a missing file is a diagnostic.

## VS Code

The repository's [`editors/vscode`](https://github.com/sakumaboo/isoline/tree/main/editors/vscode)
folder is a minimal VS Code extension. It adds syntax highlighting (keywords, types,
numbers, colour literals, strings, `#[...]` attributes and comments), bracket
matching, `Ctrl+/` comment toggling, and starts `isoline lsp` for the rest. It is not
published to the marketplace. To run it from a clone of the repository:

1. Install the `isoline` binary (`cargo install --path crates/isoline-cli` from the
   repository root), or set `isoline.server.path` to it.
2. In `editors/vscode`, run `npm install`, then `npm run compile`.
3. Open that folder in VS Code and press `F5`. This starts an Extension Development
   Host with the extension loaded. Or package it with `npx @vscode/vsce package` and
   install the `.vsix` file.

| Setting | Default | |
|---|---|---|
| `isoline.server.path` | `isoline` | The binary that runs `isoline lsp`: a path, or a name on `PATH`. |

The command **isoline: Restart Language Server** restarts the server, for example
after you rebuild the binary.

When the server sees that its binary was replaced (a reinstall while it runs), it
shows a message once: "isoline was updated … Restart the language server". On
Windows, a plain `cargo install` fails with `Access is denied. (os error 5)` while
VS Code runs the server. Update with `scripts\install.ps1` instead, which renames
the running binary aside before it installs
([Getting started](../getting-started.md#update)).

## Neovim

```lua
vim.filetype.add({ extension = { isoline = "isoline" } })
vim.lsp.config("isoline", { cmd = { "isoline", "lsp" }, filetypes = { "isoline" } })
vim.lsp.enable("isoline")
```

## Other editors

Configure your editor's LSP client to run `isoline lsp` for files ending in
`.isoline`. The server uses UTF-16 columns, the protocol's default, and syncs whole
documents.
