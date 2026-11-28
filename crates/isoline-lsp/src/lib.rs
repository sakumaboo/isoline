//! The isoline language server (#102, docs/design/editor.md): `isoline lsp`
//! speaks the Language Server Protocol over stdin/stdout, so other editors
//! (VS Code, Neovim, Zed, …) get what the editor's code pane has.
//!
//! Every answer comes from the code the editor and the CLI already share:
//! the compiler's diagnostics, [`isoline_edit::complete`] (completion and
//! signature help, #57), [`isoline_edit::help`] (hover and go to definition,
//! #40), [`isoline_edit::refactor`] (references and rename, #17),
//! [`isoline_lang::fmt`] (formatting) and [`isoline_edit::literal`] (colour
//! swatches, the #98 constructors written back in their own form).
//!
//! Documents are synced whole (`TextDocumentSyncKind::FULL`) and compiled
//! on every change; positions are UTF-16 columns, the protocol's default.

mod features;
pub mod pos;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use isoline_core::ImageLoader;
use isoline_lang::{Compiled, Images, Options};
use lsp_server::{Connection, ErrorCode, Message, Notification, Request, Response};
use lsp_types::{
    ColorProviderCapability, CompletionOptions, HoverProviderCapability, InitializeParams, OneOf,
    RenameOptions, ServerCapabilities, SignatureHelpOptions, TextDocumentSyncCapability,
    TextDocumentSyncKind, Uri,
};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// Run the server on stdin/stdout until the client says `exit`. `loader`
/// reads `image()` inputs (relative to each graph's folder); without one,
/// images are never read and every path stands for a valid image.
pub fn stdio(loader: Option<Arc<dyn ImageLoader>>) -> Result<(), String> {
    stdio_with(loader, &|| None)
}

/// [`stdio`], with a `notice` asked after each message: the first time it
/// has one (say, "this binary was reinstalled", #157), the server shows
/// it to the user (`window/showMessage`), once.
pub fn stdio_with(
    loader: Option<Arc<dyn ImageLoader>>,
    notice: &dyn Fn() -> Option<String>,
) -> Result<(), String> {
    let (conn, io) = Connection::stdio();
    serve_with(&conn, loader, notice).map_err(|e| e.to_string())?;
    drop(conn);
    io.join().map_err(|e| e.to_string())
}

/// Run the server on `conn` (stdio, or [`Connection::memory`] in tests):
/// the `initialize` handshake, then requests and notifications until
/// `shutdown` and `exit`.
pub fn serve(
    conn: &Connection,
    loader: Option<Arc<dyn ImageLoader>>,
) -> Result<(), lsp_server::ProtocolError> {
    serve_with(conn, loader, &|| None)
}

/// [`serve`], with a `notice` shown once, as [`stdio_with`] does.
pub fn serve_with(
    conn: &Connection,
    loader: Option<Arc<dyn ImageLoader>>,
    notice: &dyn Fn() -> Option<String>,
) -> Result<(), lsp_server::ProtocolError> {
    let (id, params) = conn.initialize_start()?;
    let params: InitializeParams = serde_json::from_value(params).unwrap_or_default();
    let snippets = params
        .capabilities
        .text_document
        .as_ref()
        .and_then(|t| t.completion.as_ref())
        .and_then(|c| c.completion_item.as_ref())
        .and_then(|i| i.snippet_support)
        .unwrap_or(false);
    let result = serde_json::json!({
        "capabilities": capabilities(),
        "serverInfo": { "name": "isoline", "version": env!("CARGO_PKG_VERSION") },
    });
    conn.initialize_finish(id, result)?;
    let mut server = Server {
        docs: HashMap::new(),
        loader,
        snippets,
    };
    let mut noticed = false;
    for msg in &conn.receiver {
        if !noticed && let Some(message) = notice() {
            noticed = true;
            let params = lsp_types::ShowMessageParams {
                typ: lsp_types::MessageType::WARNING,
                message,
            };
            send(
                conn,
                Notification::new("window/showMessage".into(), params).into(),
            );
        }
        match msg {
            Message::Request(req) => {
                if conn.handle_shutdown(&req)? {
                    return Ok(());
                }
                let resp = server.request(req);
                send(conn, resp.into());
            }
            Message::Notification(n) => {
                for out in server.notification(n) {
                    send(conn, out.into());
                }
            }
            Message::Response(_) => {}
        }
    }
    Ok(())
}

fn send(conn: &Connection, msg: Message) {
    // The client is gone: the loop ends when the receiver closes.
    let _ = conn.sender.send(msg);
}

/// What the server can do.
pub fn capabilities() -> ServerCapabilities {
    ServerCapabilities {
        text_document_sync: Some(TextDocumentSyncCapability::Kind(TextDocumentSyncKind::FULL)),
        completion_provider: Some(CompletionOptions {
            trigger_characters: Some(vec![".".into(), "[".into()]),
            ..CompletionOptions::default()
        }),
        signature_help_provider: Some(SignatureHelpOptions {
            trigger_characters: Some(vec!["(".into(), ",".into()]),
            retrigger_characters: Some(vec!["=".into()]),
            ..SignatureHelpOptions::default()
        }),
        hover_provider: Some(HoverProviderCapability::Simple(true)),
        definition_provider: Some(OneOf::Left(true)),
        references_provider: Some(OneOf::Left(true)),
        rename_provider: Some(OneOf::Right(RenameOptions {
            prepare_provider: Some(true),
            work_done_progress_options: Default::default(),
        })),
        document_formatting_provider: Some(OneOf::Left(true)),
        color_provider: Some(ColorProviderCapability::Simple(true)),
        document_symbol_provider: Some(OneOf::Left(true)),
        ..ServerCapabilities::default()
    }
}

/// An open document.
struct Doc {
    text: String,
    compiled: Compiled,
    /// The last text that compiled without errors, and its compile: what
    /// completion types names from while the current text is broken (as
    /// the editor does).
    last_ok: Option<(String, Compiled)>,
}

impl Doc {
    /// The text and compile completion types names from.
    fn typing(&self) -> (&str, &Compiled) {
        match &self.last_ok {
            Some((t, c)) if self.compiled.has_errors() => (t, c),
            _ => (&self.text, &self.compiled),
        }
    }
}

struct Server {
    docs: HashMap<Uri, Doc>,
    loader: Option<Arc<dyn ImageLoader>>,
    /// The client takes snippets in completion items.
    snippets: bool,
}

/// A request's failure: an LSP error code and a message.
type Failure = (ErrorCode, String);

impl Server {
    fn compile(&self, uri: &Uri, text: &str) -> Compiled {
        let images = match &self.loader {
            Some(l) => Images::new(
                file_path(uri).and_then(|p| p.parent().map(PathBuf::from)),
                l.clone(),
            ),
            None => Images::stub(),
        };
        isoline_lang::compile(
            text,
            &Options {
                images,
                ..Options::default()
            },
        )
    }

    /// Store `text` as the content of `uri` and compile it; returns the
    /// diagnostics to publish.
    fn update(&mut self, uri: Uri, text: String) -> Notification {
        let compiled = self.compile(&uri, &text);
        let last_ok = self.docs.remove(&uri).and_then(|d| {
            if d.compiled.has_errors() {
                d.last_ok
            } else {
                Some((d.text, d.compiled))
            }
        });
        let doc = Doc {
            text,
            compiled,
            last_ok,
        };
        let params = features::diagnostics(&uri, &doc);
        self.docs.insert(uri, doc);
        Notification::new("textDocument/publishDiagnostics".into(), params)
    }

    fn notification(&mut self, n: Notification) -> Vec<Notification> {
        use lsp_types::{
            DidChangeTextDocumentParams, DidCloseTextDocumentParams, DidOpenTextDocumentParams,
            PublishDiagnosticsParams,
        };
        match n.method.as_str() {
            "textDocument/didOpen" => {
                let Ok(p) = serde_json::from_value::<DidOpenTextDocumentParams>(n.params) else {
                    return Vec::new();
                };
                vec![self.update(p.text_document.uri, p.text_document.text)]
            }
            "textDocument/didChange" => {
                let Ok(p) = serde_json::from_value::<DidChangeTextDocumentParams>(n.params) else {
                    return Vec::new();
                };
                // Full sync: the last change is the whole text.
                match p.content_changes.into_iter().last() {
                    Some(c) => vec![self.update(p.text_document.uri, c.text)],
                    None => Vec::new(),
                }
            }
            "textDocument/didClose" => {
                let Ok(p) = serde_json::from_value::<DidCloseTextDocumentParams>(n.params) else {
                    return Vec::new();
                };
                self.docs.remove(&p.text_document.uri);
                let clear = PublishDiagnosticsParams::new(p.text_document.uri, Vec::new(), None);
                vec![Notification::new(
                    "textDocument/publishDiagnostics".into(),
                    clear,
                )]
            }
            _ => Vec::new(),
        }
    }

    fn doc(&self, uri: &Uri) -> Result<&Doc, Failure> {
        self.docs.get(uri).ok_or_else(|| {
            (
                ErrorCode::InvalidParams,
                format!("{} is not open", uri.as_str()),
            )
        })
    }

    fn request(&mut self, req: Request) -> Response {
        let id = req.id.clone();
        let result = match req.method.as_str() {
            "textDocument/completion" => self.call(req, features::completion),
            "textDocument/signatureHelp" => self.call(req, features::signature_help),
            "textDocument/hover" => self.call(req, features::hover),
            "textDocument/definition" => self.call(req, features::definition),
            "textDocument/references" => self.call(req, features::references),
            "textDocument/prepareRename" => self.call(req, features::prepare_rename),
            "textDocument/rename" => self.call(req, features::rename),
            "textDocument/formatting" => self.call(req, features::formatting),
            "textDocument/documentColor" => self.call(req, features::document_color),
            "textDocument/colorPresentation" => self.call(req, features::color_presentation),
            "textDocument/documentSymbol" => self.call(req, features::document_symbol),
            m => Err((ErrorCode::MethodNotFound, format!("unknown request `{m}`"))),
        };
        match result {
            Ok(v) => Response::new_ok(id, v),
            Err((code, message)) => Response::new_err(id, code as i32, message),
        }
    }

    /// Decode `req`'s params, run `f` on them and encode its answer.
    fn call<P: DeserializeOwned, R: Serialize>(
        &self,
        req: Request,
        f: impl FnOnce(&Server, P) -> Result<R, Failure>,
    ) -> Result<serde_json::Value, Failure> {
        let p: P = serde_json::from_value(req.params)
            .map_err(|e| (ErrorCode::InvalidParams, e.to_string()))?;
        let r = f(self, p)?;
        serde_json::to_value(r).map_err(|e| (ErrorCode::InternalError, e.to_string()))
    }
}

/// The local path of a `file:` URI (`file:///C:/a%20b/x.isoline` is
/// `C:/a b/x.isoline` on Windows, `/a b/x.isoline` elsewhere).
pub fn file_path(uri: &Uri) -> Option<PathBuf> {
    let rest = uri.as_str().strip_prefix("file://")?;
    // Only local files: `file:///…` (or `file://localhost/…`).
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.starts_with('/') {
        return None;
    }
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%'
            && let (Some(h), Some(l)) = (
                bytes.get(i + 1).and_then(|&b| hex(b)),
                bytes.get(i + 2).and_then(|&b| hex(b)),
            )
        {
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let path = String::from_utf8(out).ok()?;
    // `/C:/…`: a Windows drive.
    let b = path.as_bytes();
    let path = if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
        path[1..].to_string()
    } else {
        path
    };
    Some(PathBuf::from(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_uris_are_paths() {
        let p = |s: &str| file_path(&s.parse().unwrap());
        assert_eq!(
            p("file:///C:/a%20b/x.isoline"),
            Some(PathBuf::from("C:/a b/x.isoline"))
        );
        assert_eq!(
            p("file:///home/me/x.isoline"),
            Some(PathBuf::from("/home/me/x.isoline"))
        );
        assert_eq!(p("untitled:Untitled-1"), None);
    }
}
