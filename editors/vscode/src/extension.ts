// The isoline extension: a TextMate grammar for highlighting (declared in
// package.json) and a client for the language server, `isoline lsp`
// (#102), which does everything else.

import * as vscode from "vscode";
import {
  LanguageClient,
  LanguageClientOptions,
  ServerOptions,
} from "vscode-languageclient/node";

let client: LanguageClient | undefined;

/** Start `isoline lsp` with the configured binary. */
async function start(): Promise<void> {
  const config = vscode.workspace.getConfiguration("isoline");
  const command = config.get<string>("server.path") || "isoline";
  const server: ServerOptions = { command, args: ["lsp"] };
  const options: LanguageClientOptions = {
    documentSelector: [{ language: "isoline" }],
  };
  client = new LanguageClient("isoline", "isoline", server, options);
  try {
    await client.start();
  } catch (e) {
    client = undefined;
    vscode.window.showErrorMessage(
      `isoline: could not start \`${command} lsp\` (${e}). ` +
        "Install isoline, or set `isoline.server.path`.",
    );
  }
}

async function restart(): Promise<void> {
  if (client) {
    await client.stop();
    client = undefined;
  }
  await start();
}

export async function activate(context: vscode.ExtensionContext): Promise<void> {
  context.subscriptions.push(
    vscode.commands.registerCommand("isoline.restartServer", restart),
    vscode.workspace.onDidChangeConfiguration((e) => {
      if (e.affectsConfiguration("isoline.server")) {
        void restart();
      }
    }),
  );
  await start();
}

export function deactivate(): Thenable<void> | undefined {
  return client?.stop();
}
