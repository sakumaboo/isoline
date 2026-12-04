//! The language server driven over an in-memory connection with JSON-RPC
//! messages, as a client would: one test per capability (#102).

use std::thread::JoinHandle;
use std::time::Duration;

use lsp_server::{Connection, Message, Notification, Request, RequestId};
use serde_json::{Value, json};

const URI: &str = "file:///tmp/graph.isoline";

struct Client {
    conn: Connection,
    server: Option<JoinHandle<()>>,
    next: i32,
    /// Notifications received while waiting for responses.
    pending: Vec<Notification>,
    /// The `initialize` result.
    init: Value,
}

impl Client {
    /// A server, initialised by a client that takes snippets.
    fn start() -> Client {
        Client::with(json!({
            "textDocument": { "completion": { "completionItem": { "snippetSupport": true } } }
        }))
    }

    fn with(capabilities: Value) -> Client {
        let (server, conn) = Connection::memory();
        let handle = std::thread::spawn(move || {
            isoline_lsp::serve(&server, None).expect("the server runs");
        });
        let mut c = Client {
            conn,
            server: Some(handle),
            next: 0,
            pending: Vec::new(),
            init: Value::Null,
        };
        c.init = c.request(
            "initialize",
            json!({ "processId": null, "rootUri": null, "capabilities": capabilities }),
        );
        c.notify("initialized", json!({}));
        c
    }

    fn notify(&self, method: &str, params: Value) {
        self.conn
            .sender
            .send(Message::Notification(Notification::new(
                method.into(),
                params,
            )))
            .unwrap();
    }

    fn recv(&self) -> Message {
        self.conn
            .receiver
            .recv_timeout(Duration::from_secs(30))
            .expect("a message from the server")
    }

    /// The raw response to a request: `Ok(result)` or `Err(message)`.
    fn try_request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.next += 1;
        let id = RequestId::from(self.next);
        self.conn
            .sender
            .send(Message::Request(Request::new(
                id.clone(),
                method.into(),
                params,
            )))
            .unwrap();
        loop {
            match self.recv() {
                Message::Response(r) if r.id == id => {
                    // Through JSON, as on the wire.
                    let v = serde_json::to_value(&r).unwrap();
                    return match v.get("error") {
                        Some(e) => Err(e["message"].as_str().unwrap_or("").to_string()),
                        None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
                    };
                }
                Message::Notification(n) => self.pending.push(n),
                m => panic!("unexpected {m:?}"),
            }
        }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.try_request(method, params)
            .unwrap_or_else(|e| panic!("{method} failed: {e}"))
    }

    /// The next diagnostics published.
    fn diagnostics(&mut self) -> Vec<Value> {
        let n = match self
            .pending
            .iter()
            .position(|n| n.method == "textDocument/publishDiagnostics")
        {
            Some(i) => self.pending.remove(i),
            None => match self.recv() {
                Message::Notification(n) if n.method == "textDocument/publishDiagnostics" => n,
                m => panic!("unexpected {m:?}"),
            },
        };
        assert_eq!(n.params["uri"], URI);
        n.params["diagnostics"].as_array().unwrap().clone()
    }

    /// Open `text` as the document; returns its diagnostics.
    fn open(&mut self, text: &str) -> Vec<Value> {
        self.notify(
            "textDocument/didOpen",
            json!({ "textDocument": {
                "uri": URI, "languageId": "isoline", "version": 1, "text": text
            } }),
        );
        self.diagnostics()
    }

    fn change(&mut self, text: &str) -> Vec<Value> {
        self.notify(
            "textDocument/didChange",
            json!({
                "textDocument": { "uri": URI, "version": 2 },
                "contentChanges": [{ "text": text }]
            }),
        );
        self.diagnostics()
    }

    /// A request at the position of the `|` in `src`, which is opened
    /// without it.
    fn at(&mut self, method: &str, src: &str, extra: Value) -> Value {
        let (text, pos) = cursor(src);
        self.open(&text);
        let mut params = json!({ "textDocument": { "uri": URI }, "position": pos });
        if let (Some(p), Some(e)) = (params.as_object_mut(), extra.as_object()) {
            p.extend(e.clone());
        }
        self.request(method, params)
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        assert_eq!(self.request("shutdown", Value::Null), Value::Null);
        self.notify("exit", Value::Null);
        self.server.take().unwrap().join().unwrap();
    }
}

/// `src` without its `|`, and the `|`'s position (ASCII only).
fn cursor(src: &str) -> (String, Value) {
    // Not the `|` of a `|>`.
    let i = src
        .match_indices('|')
        .map(|(i, _)| i)
        .find(|&i| !src[i..].starts_with("|>"))
        .expect("a cursor");
    let before = &src[..i];
    let line = before.matches('\n').count();
    let col = before.len() - before.rfind('\n').map_or(0, |n| n + 1);
    (
        format!("{before}{}", &src[i + 1..]),
        json!({ "line": line, "character": col }),
    )
}

fn range(l0: u64, c0: u64, l1: u64, c1: u64) -> Value {
    json!({ "start": { "line": l0, "character": c0 }, "end": { "line": l1, "character": c1 } })
}

/// `text` with `edits` (LSP `TextEdit`s on ASCII text) applied.
fn apply(text: &str, edits: &[Value]) -> String {
    let offset = |p: &Value| {
        let line = p["line"].as_u64().unwrap() as usize;
        let start: usize = text.split_inclusive('\n').take(line).map(str::len).sum();
        start + p["character"].as_u64().unwrap() as usize
    };
    let mut edits: Vec<_> = edits
        .iter()
        .map(|e| {
            (
                offset(&e["range"]["start"]),
                offset(&e["range"]["end"]),
                e["newText"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    edits.sort_by_key(|e| std::cmp::Reverse(e.0));
    let mut out = text.to_string();
    for (a, b, t) in edits {
        out.replace_range(a..b, &t);
    }
    out
}

const GRAPH: &str = "param scale: int = 6 in 1..32
let tint = rgb8(255, 136, 0)

block terrain(freq: int = scale) -> (height: float, coast: float) {
    let h = fbm(uv, freq=freq)
    (height: h, coast: h |> smoothstep(0.4, 0.5))
}

fn ring(p: vec2, r: float) -> sdf = circle(p, r)

let lit = terrain.height * 0.5
let mask = ring(uv, 0.3) |> fill
out albedo = mix(#102030, tint, lit * mask)
";

#[test]
fn initialize_advertises_every_capability() {
    let c = Client::start();
    let caps = &c.init["capabilities"];
    for k in [
        "completionProvider",
        "signatureHelpProvider",
        "hoverProvider",
        "definitionProvider",
        "referencesProvider",
        "renameProvider",
        "documentFormattingProvider",
        "colorProvider",
        "documentSymbolProvider",
    ] {
        assert!(!caps[k].is_null(), "{k}");
    }
    // Full-document sync.
    assert_eq!(caps["textDocumentSync"], 1);
    assert_eq!(c.init["serverInfo"]["name"], "isoline");
}

#[test]
fn diagnostics_follow_the_text() {
    let mut c = Client::start();
    assert_eq!(c.open(GRAPH), Vec::<Value>::new());
    // An unknown name: an error at the name, with the compiler's code.
    let d = c.change("let a = nope * 2\nout o = a\n");
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0]["severity"], 1);
    assert_eq!(d[0]["source"], "isoline");
    assert!(d[0]["code"].as_str().unwrap().starts_with('E'));
    assert_eq!(d[0]["range"], range(0, 8, 0, 12));
    // Fixed: cleared.
    assert_eq!(
        c.change("let a = uv.x * 2\nout o = a\n"),
        Vec::<Value>::new()
    );
    // Closing clears them too.
    c.change("let a = nope\nout o = a\n");
    c.notify(
        "textDocument/didClose",
        json!({ "textDocument": { "uri": URI } }),
    );
    assert_eq!(c.diagnostics(), Vec::<Value>::new());
}

#[test]
fn diagnostic_columns_are_utf16() {
    let mut c = Client::start();
    // `é` is two bytes and one UTF-16 unit; `😀` four bytes and two units.
    let d = c.open("// é😀\nlet a = image(\"é😀.png\").r + nope\nout o = a\n");
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0]["range"], range(1, 29, 1, 33));
}

#[test]
fn completion_lists_builtins_and_names_with_snippets() {
    let mut c = Client::start();
    let r = c.at(
        "textDocument/completion",
        "param scale = 4\nlet a = fb|\nout o = a\n",
        json!({}),
    );
    assert_eq!(r["isIncomplete"], true);
    let items = r["items"].as_array().unwrap();
    let fbm = items.iter().find(|i| i["label"] == "fbm").expect("fbm");
    assert_eq!(fbm["kind"], 3); // Function
    assert_eq!(fbm["insertTextFormat"], 2); // Snippet
    // No required argument: the cursor goes between the parentheses.
    assert_eq!(fbm["textEdit"]["newText"], "fbm($0)");
    assert_eq!(fbm["textEdit"]["range"], range(1, 8, 1, 10));
    assert!(
        fbm["documentation"]["value"]
            .as_str()
            .unwrap()
            .starts_with("fbm(")
    );
    // The best match first.
    assert_eq!(items[0]["label"], "fbm");
    // Required arguments as the palette writes them, the first a tab stop.
    let r = c.at("textDocument/completion", "let a = mi|\n", json!({}));
    let mix = r["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["label"] == "mix")
        .expect("mix")
        .clone();
    assert_eq!(mix["textEdit"]["newText"], "mix(${1:0.5}, 0.5, 0.5)");

    // Names in scope, typed.
    let r = c.at(
        "textDocument/completion",
        "param scale = 4\nlet a = sc|\n",
        json!({}),
    );
    let scale = r["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["label"] == "scale")
        .expect("scale")
        .clone();
    assert_eq!(scale["detail"], "int · param");
    assert_eq!(scale["textEdit"]["newText"], "scale$0");

    // Keywords at the start of a statement; a block's outputs after `.`.
    let r = c.at("textDocument/completion", "|", json!({}));
    let labels: Vec<&str> = r["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["label"].as_str().unwrap())
        .collect();
    assert!(labels.contains(&"param") && labels.contains(&"block"));
    let src = GRAPH.replace("let lit = terrain.height", "let lit = terrain.|height");
    let r = c.at("textDocument/completion", &src, json!({}));
    let labels: Vec<&str> = r["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["label"].as_str().unwrap())
        .collect();
    assert_eq!(labels, ["height", "coast"]);
    // Nothing inside a comment.
    let r = c.at("textDocument/completion", "// fb|\n", json!({}));
    assert_eq!(r["items"], json!([]));
    // An `out`'s export settings are attributes (#152, #215).
    let r = c.at("textDocument/completion", "#[|\nout o = uv.x\n", json!({}));
    let items = r["items"].as_array().unwrap();
    for (name, says) in [("export", "preview-only"), ("size", "export size")] {
        let item = items
            .iter()
            .find(|i| i["label"] == name)
            .unwrap_or_else(|| panic!("{name}: {items:?}"));
        assert!(item.to_string().contains(says), "{item}");
    }
}

/// #178: a shape's `center` is offered where an argument name may go.
#[test]
fn completion_offers_a_shapes_center() {
    let mut c = Client::start();
    let r = c.at(
        "textDocument/completion",
        "out o = circle(uv, ce|",
        json!({}),
    );
    let items = r["items"].as_array().unwrap();
    assert!(items.iter().any(|i| i["label"] == "center="), "{items:?}");
}

#[test]
fn completion_without_snippets_is_plain_text() {
    let mut c = Client::with(json!({}));
    let r = c.at("textDocument/completion", "let a = fb|\n", json!({}));
    let fbm = r["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["label"] == "fbm")
        .unwrap()
        .clone();
    assert_eq!(fbm["insertTextFormat"], 1);
    assert_eq!(fbm["textEdit"]["newText"], "fbm()");
}

#[test]
fn signature_help_marks_the_current_parameter() {
    let mut c = Client::start();
    let r = c.at(
        "textDocument/signatureHelp",
        "let a = fbm(uv, |)\n",
        json!({}),
    );
    let sig = &r["signatures"][0];
    let label = sig["label"].as_str().unwrap();
    assert!(label.starts_with("fbm(p: vec2"), "{label}");
    let k = r["activeParameter"].as_u64().unwrap() as usize;
    assert_eq!(k, 1);
    let [a, b] = [0, 1].map(|j| sig["parameters"][k]["label"][j].as_u64().unwrap() as usize);
    assert!(label[a..b].starts_with("freq:"), "{}", &label[a..b]);
    assert!(!sig["documentation"]["value"].as_str().unwrap().is_empty());
    // A `fn` of the file.
    let src = GRAPH.replace("ring(uv, 0.3)", "ring(uv, |0.3)");
    let r = c.at("textDocument/signatureHelp", &src, json!({}));
    assert!(
        r["signatures"][0]["label"]
            .as_str()
            .unwrap()
            .starts_with("fn ring(p: vec2, r: float)")
    );
    assert_eq!(r["activeParameter"], 1);
    // Outside a call: none.
    let r = c.at("textDocument/signatureHelp", "let a = |1\n", json!({}));
    assert_eq!(r, Value::Null);
}

#[test]
fn hover_shows_the_help_tooltip() {
    let mut c = Client::start();
    let src = GRAPH.replace("fbm(uv", "fb|m(uv");
    let r = c.at("textDocument/hover", &src, json!({}));
    let v = r["contents"]["value"].as_str().unwrap();
    assert!(v.starts_with("```isoline\nfbm("), "{v}");
    assert_eq!(r["range"], range(4, 12, 4, 15));
    // A param, from its reference.
    let src = GRAPH.replace("freq: int = scale", "freq: int = sca|le");
    let r = c.at("textDocument/hover", &src, json!({}));
    assert_eq!(
        r["contents"]["value"],
        "```isoline\nparam scale: int = 6 in 1..32\n```"
    );
    // An implicit value, at the end of the word.
    let src = GRAPH.replace("ring(uv,", "ring(uv|,");
    let r = c.at("textDocument/hover", &src, json!({}));
    assert!(
        r["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("uv: vec2")
    );
    // A shape's signature shows its optional `center` (#178).
    let r = c.at("textDocument/hover", "out o = cir|cle(uv)\n", json!({}));
    let v = r["contents"]["value"].as_str().unwrap();
    assert!(v.contains("center: vec2"), "{v}");
    // Nothing on a number.
    let r = c.at("textDocument/hover", "let a = 1|2\n", json!({}));
    assert_eq!(r, Value::Null);
}

#[test]
fn definition_and_references() {
    let mut c = Client::start();
    // `terrain.height` goes to the block.
    let src = GRAPH.replace("let lit = terrain", "let lit = ter|rain");
    let r = c.at("textDocument/definition", &src, json!({}));
    assert_eq!(r["uri"], URI);
    assert_eq!(r["range"], range(3, 6, 3, 13));
    // A `fn`, from its call.
    let src = GRAPH.replace("let mask = ring", "let mask = ri|ng");
    let r = c.at("textDocument/definition", &src, json!({}));
    assert_eq!(r["range"], range(8, 3, 8, 7));
    // A builtin has none.
    let src = GRAPH.replace("fbm(uv", "fb|m(uv");
    assert_eq!(
        c.at("textDocument/definition", &src, json!({})),
        Value::Null
    );

    // References of `scale`, from its definition.
    let src = GRAPH.replace("param scale", "param sc|ale");
    let r = c.at(
        "textDocument/references",
        &src,
        json!({ "context": { "includeDeclaration": true } }),
    );
    let ranges: Vec<&Value> = r.as_array().unwrap().iter().map(|l| &l["range"]).collect();
    assert_eq!(ranges, [&range(0, 6, 0, 11), &range(3, 26, 3, 31)]);
    // Of a `fn`, without the declaration.
    let src = GRAPH.replace("fn ring", "fn ri|ng");
    let r = c.at(
        "textDocument/references",
        &src,
        json!({ "context": { "includeDeclaration": false } }),
    );
    let ranges: Vec<&Value> = r.as_array().unwrap().iter().map(|l| &l["range"]).collect();
    assert_eq!(ranges, [&range(11, 11, 11, 15)]);
}

#[test]
fn rename_uses_the_editor_refactor() {
    let mut c = Client::start();
    let src = GRAPH.replace("let lit = terrain", "let lit = ter|rain");
    let (text, pos) = cursor(&src);
    c.open(&text);
    let doc = json!({ "uri": URI });
    let r = c.request(
        "textDocument/prepareRename",
        json!({ "textDocument": doc, "position": pos }),
    );
    assert_eq!(r["placeholder"], "terrain");
    assert_eq!(r["range"], range(3, 6, 3, 13));
    let r = c.request(
        "textDocument/rename",
        json!({ "textDocument": doc, "position": pos, "newName": "land" }),
    );
    let edits = r["changes"][URI].as_array().unwrap();
    let new = apply(&text, edits);
    assert_eq!(new, GRAPH.replace("terrain", "land"));
    // Refused: a builtin's name, with the refactor's reason.
    let e = c
        .try_request(
            "textDocument/rename",
            json!({ "textDocument": doc, "position": pos, "newName": "fbm" }),
        )
        .unwrap_err();
    assert!(e.contains("builtin"), "{e}");
    // A `fn` renames its calls too.
    let src = GRAPH.replace("fn ring", "fn ri|ng");
    let (text, pos) = cursor(&src);
    c.open(&text);
    let r = c.request(
        "textDocument/rename",
        json!({ "textDocument": doc, "position": pos, "newName": "disc" }),
    );
    let new = apply(&text, r["changes"][URI].as_array().unwrap());
    assert_eq!(new, GRAPH.replace("ring(", "disc("));
    // Nothing to rename on a builtin.
    let src = GRAPH.replace("fbm(uv", "fb|m(uv");
    let (text, pos) = cursor(&src);
    c.open(&text);
    assert!(
        c.try_request(
            "textDocument/prepareRename",
            json!({ "textDocument": doc, "position": pos })
        )
        .is_err()
    );
}

#[test]
fn formatting_is_fmt() {
    let mut c = Client::start();
    let messy = "param  scale = 4\nlet a=scale*2   // twice\nout o = a\n";
    c.open(messy);
    let params = json!({
        "textDocument": { "uri": URI },
        "options": { "tabSize": 4, "insertSpaces": true }
    });
    let r = c.request("textDocument/formatting", params.clone());
    let new = apply(messy, r.as_array().unwrap());
    assert_eq!(new, isoline_lang::fmt::format(messy).unwrap());
    // Formatted: no edits. Broken: none either.
    c.change(&new);
    assert_eq!(
        c.request("textDocument/formatting", params.clone()),
        json!([])
    );
    c.change("let a = (\n");
    assert_eq!(c.request("textDocument/formatting", params), json!([]));
}

#[test]
fn colours_and_their_presentations() {
    let mut c = Client::start();
    c.open(GRAPH);
    let r = c.request(
        "textDocument/documentColor",
        json!({ "textDocument": { "uri": URI } }),
    );
    let colours = r.as_array().unwrap();
    assert_eq!(colours.len(), 2, "{colours:?}");
    // The #98 constructor call and the literal.
    assert_eq!(colours[0]["range"], range(1, 11, 1, 28));
    assert_eq!(colours[0]["color"]["red"], 1.0);
    assert_eq!(colours[1]["range"], range(12, 17, 12, 24));
    let close = |v: &Value, x: f64| (v.as_f64().unwrap() - x).abs() < 1e-6;
    assert!(close(&colours[1]["color"]["green"], 32.0 / 255.0));
    // Written back in the call's own form, then as a literal.
    let blue = json!({ "red": 0.0, "green": 0.0, "blue": 1.0, "alpha": 1.0 });
    let r = c.request(
        "textDocument/colorPresentation",
        json!({ "textDocument": { "uri": URI }, "color": blue, "range": colours[0]["range"] }),
    );
    let labels: Vec<&str> = r
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["label"].as_str().unwrap())
        .collect();
    assert_eq!(labels, ["rgb8(0, 0, 255)", "#0000ff"]);
    assert_eq!(r[0]["textEdit"]["range"], colours[0]["range"]);
    let r = c.request(
        "textDocument/colorPresentation",
        json!({ "textDocument": { "uri": URI }, "color": blue, "range": colours[1]["range"] }),
    );
    assert_eq!(r[0]["label"], "#0000ff");
    assert_eq!(r.as_array().unwrap().len(), 1);
}

#[test]
fn document_symbols_are_the_items() {
    let mut c = Client::start();
    c.open(GRAPH);
    let r = c.request(
        "textDocument/documentSymbol",
        json!({ "textDocument": { "uri": URI } }),
    );
    let syms = r.as_array().unwrap();
    let names: Vec<&str> = syms.iter().map(|s| s["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        ["scale", "tint", "terrain", "ring", "lit", "mask", "albedo"]
    );
    assert_eq!(syms[0]["detail"], "param: int");
    assert_eq!(syms[0]["kind"], 14); // Constant
    assert_eq!(syms[2]["kind"], 5); // Class
    let ports: Vec<&str> = syms[2]["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(ports, ["freq", "height", "coast"]);
    assert_eq!(syms[2]["selectionRange"], range(3, 6, 3, 13));
    assert_eq!(syms[3]["kind"], 12); // Function
    assert_eq!(syms[3]["detail"], "fn ring(p: vec2, r: float) -> sdf");
    assert_eq!(syms[4]["detail"], "let: float");
    assert_eq!(syms[6]["detail"], "out: color");
}

#[test]
fn unknown_requests_and_documents_fail() {
    let mut c = Client::start();
    let e = c.try_request("isoline/nope", json!({})).unwrap_err();
    assert!(e.contains("unknown request"), "{e}");
    let e = c
        .try_request(
            "textDocument/documentSymbol",
            json!({ "textDocument": { "uri": "file:///nowhere.isoline" } }),
        )
        .unwrap_err();
    assert!(e.contains("not open"), "{e}");
}

/// A notice (a reinstalled binary, #157) is shown with `window/showMessage`
/// once, the first time there is one.
#[test]
fn a_notice_is_shown_once() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let (server, conn) = Connection::memory();
    let stale = Arc::new(AtomicBool::new(false));
    let flag = stale.clone();
    let handle = std::thread::spawn(move || {
        let notice = || {
            flag.load(Ordering::Relaxed)
                .then(|| "isoline was updated".to_string())
        };
        isoline_lsp::serve_with(&server, None, &notice).expect("the server runs");
    });
    let mut c = Client {
        conn,
        server: Some(handle),
        next: 0,
        pending: Vec::new(),
        init: Value::Null,
    };
    let shown = |c: &Client| {
        c.pending
            .iter()
            .filter(|n| n.method == "window/showMessage")
            .count()
    };
    c.request(
        "initialize",
        json!({ "processId": null, "capabilities": {} }),
    );
    c.notify("initialized", json!({}));
    let _ = c.try_request(
        "textDocument/documentSymbol",
        json!({ "textDocument": { "uri": URI } }),
    );
    assert_eq!(shown(&c), 0, "{:?}", c.pending);
    stale.store(true, Ordering::Relaxed);
    let _ = c.try_request(
        "textDocument/documentSymbol",
        json!({ "textDocument": { "uri": URI } }),
    );
    let _ = c.try_request(
        "textDocument/documentSymbol",
        json!({ "textDocument": { "uri": URI } }),
    );
    assert_eq!(shown(&c), 1, "{:?}", c.pending);
    let n = c
        .pending
        .iter()
        .find(|n| n.method == "window/showMessage")
        .unwrap();
    assert_eq!(n.params["type"], 2);
    assert_eq!(n.params["message"], "isoline was updated");
}
