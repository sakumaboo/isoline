//! `isoline mcp` (#123): an MCP client speaking raw JSON-RPC to the server.
//!
//! The command tools run in-process, over an in-memory pipe; the session
//! tools run against the `isoline mcp` binary and a stand-in editor on a
//! real named pipe / Unix socket (as in `tests/session.rs`), since the
//! session directory comes from the environment.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use isoline_session::dir::new_session;
use isoline_session::server::Server;
use isoline_session::{Core, Error, EventLog, Request};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader as TokioBufReader};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn scratch(test: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("isoline-mcp-test-{}-{test}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn initialize(id: u64, client: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "initialize", "params": {
        "protocolVersion": "2025-11-25", "capabilities": {},
        "clientInfo": {"name": client, "version": "1.0"}}})
}

fn call(id: u64, tool: &str, args: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
        "params": {"name": tool, "arguments": args}})
}

/// Send `msg`; for a request, read lines until its response.
async fn rpc<W, R>(w: &mut W, r: &mut R, msg: Value) -> Option<Value>
where
    W: tokio::io::AsyncWrite + Unpin,
    R: tokio::io::AsyncBufRead + Unpin,
{
    w.write_all(format!("{msg}\n").as_bytes()).await.unwrap();
    w.flush().await.unwrap();
    let id = msg.get("id")?.clone();
    loop {
        let mut line = String::new();
        let n = r.read_line(&mut line).await.unwrap();
        assert!(n > 0, "the server hung up waiting for {msg}");
        let v: Value = serde_json::from_str(&line).unwrap();
        if v.get("id") == Some(&id) {
            return Some(v);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn tools_are_the_commands() {
    let (client, server) = tokio::io::duplex(1 << 20);
    tokio::spawn(isoline_cli::mcp::serve(server));
    let (r, mut w) = tokio::io::split(client);
    let mut r = TokioBufReader::new(r);

    let init = rpc(&mut w, &mut r, initialize(1, "claude-code"))
        .await
        .unwrap();
    assert_eq!(init["result"]["serverInfo"]["name"], "isoline", "{init}");
    assert!(
        init["result"]["capabilities"]["tools"].is_object(),
        "{init}"
    );
    rpc(
        &mut w,
        &mut r,
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    )
    .await;

    // tools/list: one tool per command, schemas from the arguments.
    let list = rpc(
        &mut w,
        &mut r,
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
    )
    .await
    .unwrap();
    let tools = list["result"]["tools"].as_array().unwrap();
    let tool = |n: &str| tools.iter().find(|t| t["name"] == n).cloned();
    for n in [
        "check",
        "build",
        "fmt",
        "nodes",
        "graph_show",
        "graph_set",
        "session_state",
        "session_snapshot",
        "session_gpu_reset",
    ] {
        assert!(tool(n).is_some(), "{n} missing: {list}");
    }
    assert!(tool("watch").is_none() && tool("lsp").is_none() && tool("mcp").is_none());
    let set = tool("graph_set").unwrap();
    assert_eq!(
        set["inputSchema"]["required"],
        json!(["file", "to", "value"])
    );
    // Every property of every tool is described (#140).
    for t in tools {
        for (k, p) in t["inputSchema"]["properties"].as_object().unwrap() {
            let d = p["description"].as_str().unwrap_or("");
            assert!(d.len() > 8, "{}.{k}: {p}", t["name"]);
        }
    }
    let apply = tool("graph_apply").unwrap();
    assert!(
        apply["inputSchema"]["properties"]["edits"]["anyOf"].is_array(),
        "{apply}"
    );
    assert!(tool("graph_set_code").is_some() && tool("graph_text").is_some());
    assert_eq!(
        set["inputSchema"]["properties"]["dry_run"]["type"],
        "boolean"
    );
    assert!(set["inputSchema"]["properties"]["as"].is_object(), "{set}");

    let d = scratch("cmds");
    let f = d.join("bricks_blocks.isoline");
    std::fs::copy(root().join("examples/bricks_blocks.isoline"), &f).unwrap();
    let file = f.to_str().unwrap();
    let before = std::fs::read_to_string(&f).unwrap();

    // check: its --json output, as text and as structured content.
    let r3 = rpc(&mut w, &mut r, call(3, "check", json!({"paths": [file]})))
        .await
        .unwrap();
    let res = &r3["result"];
    assert_eq!(res["isError"], false, "{r3}");
    assert_eq!(res["structuredContent"]["type"], "checked", "{r3}");
    assert_eq!(res["structuredContent"]["errors"], 0, "{r3}");
    let text: Value = serde_json::from_str(res["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text, res["structuredContent"]);

    // A graph edit with dry_run: the diff, and nothing written.
    let r4 = rpc(
        &mut w,
        &mut r,
        call(
            4,
            "graph_set",
            json!({"file": file, "dst": "mask.soft", "value": "-0.25", "dry_run": true}),
        ),
    )
    .await
    .unwrap();
    let res = &r4["result"];
    assert_eq!(res["isError"], false, "{r4}");
    assert_eq!(res["structuredContent"]["ok"], true, "{r4}");
    assert!(
        res["structuredContent"]["diff"]
            .as_str()
            .unwrap()
            .contains("+"),
        "{r4}"
    );
    assert_eq!(std::fs::read_to_string(&f).unwrap(), before);

    // Errors are tool errors with the isoline code: a refused edit…
    let r5 = rpc(
        &mut w,
        &mut r,
        call(
            5,
            "graph_set",
            json!({"file": file, "dst": "nope.soft", "value": "1"}),
        ),
    )
    .await
    .unwrap();
    let res = &r5["result"];
    assert_eq!(res["isError"], true, "{r5}");
    assert_eq!(res["structuredContent"]["exit_code"], 1, "{r5}");
    assert_eq!(res["structuredContent"]["code"], "not_found", "{r5}");
    assert!(
        res["structuredContent"]["message"]
            .as_str()
            .unwrap()
            .contains("nope"),
        "{r5}"
    );
    assert_eq!(std::fs::read_to_string(&f).unwrap(), before);
    // …a graph that does not compile, with its diagnostic's code…
    let bad = d.join("bad.isoline");
    std::fs::write(&bad, "out h = nothing_here\n").unwrap();
    let r6 = rpc(
        &mut w,
        &mut r,
        call(6, "check", json!({"paths": [bad.to_str().unwrap()]})),
    )
    .await
    .unwrap();
    let code = r6["result"]["structuredContent"]["code"].as_str().unwrap();
    assert!(code.starts_with('E'), "{r6}");
    // …and arguments the command does not take: `usage`.
    let r7 = rpc(&mut w, &mut r, call(7, "graph_node", json!({"file": file})))
        .await
        .unwrap();
    assert_eq!(r7["result"]["isError"], true, "{r7}");
    assert_eq!(r7["result"]["structuredContent"]["code"], "usage", "{r7}");
    let r8 = rpc(&mut w, &mut r, call(8, "check", json!({"bogus": true})))
        .await
        .unwrap();
    assert_eq!(r8["result"]["structuredContent"]["code"], "usage", "{r8}");
    // An unknown tool is a protocol error.
    let r9 = rpc(&mut w, &mut r, call(9, "nope", json!({})))
        .await
        .unwrap();
    assert!(r9["error"].is_object(), "{r9}");

    // Queries: graph_show and nodes.
    let r10 = rpc(
        &mut w,
        &mut r,
        call(10, "graph_show", json!({"file": file})),
    )
    .await
    .unwrap();
    assert!(
        r10["result"]["structuredContent"]["nodes"]
            .as_array()
            .unwrap()
            .len()
            > 1,
        "{r10}"
    );
    let r11 = rpc(&mut w, &mut r, call(11, "nodes", json!({"target": "fbm"})))
        .await
        .unwrap();
    assert_eq!(r11["result"]["isError"], false, "{r11}");
    let r12 = rpc(
        &mut w,
        &mut r,
        call(
            12,
            "nodes",
            json!({"search": "cellular", "category": "noise"}),
        ),
    )
    .await
    .unwrap();
    let found = r12["result"]["structuredContent"]["messages"][0]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["name"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert!(found.contains(&"worley".to_string()), "{r12}");
    assert!(!found.contains(&"fbm".to_string()), "{r12}");

    // Inline edits for graph_apply (#140): set-code, then set an
    // expression, one call, written.
    let r13 = rpc(
        &mut w,
        &mut r,
        call(
            13,
            "graph_apply",
            json!({"file": file, "edits": [
                {"op": "set-code", "node": "height", "code": "mask * 0.9"},
            ]}),
        ),
    )
    .await
    .unwrap();
    assert_eq!(r13["result"]["isError"], false, "{r13}");
    assert_eq!(r13["result"]["structuredContent"]["written"], true, "{r13}");
    let now = std::fs::read_to_string(&f).unwrap();
    assert!(now.contains("let height = mask * 0.9"), "{now}");
    // graph_set_code with the old argument name for the node.
    let r14 = rpc(
        &mut w,
        &mut r,
        call(
            14,
            "graph_set_code",
            json!({"file": file, "name": "height", "code": "nothing_here * 2"}),
        ),
    )
    .await
    .unwrap();
    assert_eq!(r14["result"]["isError"], true, "{r14}");
    assert!(
        r14["result"]["structuredContent"]["code"]
            .as_str()
            .unwrap()
            .starts_with('E'),
        "{r14}"
    );
    assert_eq!(std::fs::read_to_string(&f).unwrap(), now);
    // Errors that suggest: an unknown palette entry, an unknown argument.
    let r15 = rpc(
        &mut w,
        &mut r,
        call(15, "graph_add", json!({"file": file, "entry": "voronoi"})),
    )
    .await
    .unwrap();
    let res = &r15["result"]["structuredContent"];
    assert_eq!(res["code"], "not_found", "{r15}");
    assert!(
        res["message"].as_str().unwrap().contains("`worley`"),
        "{r15}"
    );
    let r16 = rpc(
        &mut w,
        &mut r,
        call(
            16,
            "graph_wire",
            json!({"file": file, "source": "a", "to": "b"}),
        ),
    )
    .await
    .unwrap();
    let res = &r16["result"]["structuredContent"];
    assert_eq!(res["code"], "usage", "{r16}");
    assert!(
        res["message"].as_str().unwrap().contains("file, from, to"),
        "{r16}"
    );
    // graph_text reads the source.
    let r17 = rpc(
        &mut w,
        &mut r,
        call(17, "graph_text", json!({"file": file})),
    )
    .await
    .unwrap();
    assert_eq!(
        r17["result"]["structuredContent"]["text"],
        now.as_str(),
        "{r17}"
    );
}

/// The stand-in editor of `tests/session.rs`, answering what MCP asks.
struct Editor {
    dir: PathBuf,
    asked: Arc<Mutex<Vec<Request>>>,
    _core: Core,
    _server: Server,
}

fn editor(test: &str) -> Editor {
    let dir = scratch(test);
    let file = dir.join("g.isoline");
    std::fs::write(&file, "param k = 2\nout k = k\n").unwrap();
    let png = dir.join("shot.png");
    std::fs::write(&png, b"\x89PNG\r\n\x1a\nfake").unwrap();
    let session = new_session(&dir.join("sessions"), Some(&file));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let a2 = asked.clone();
    let core = Core::new(
        session.token.clone(),
        json!({"pid": session.pid}),
        Arc::new(EventLog::default()),
        Arc::new(move |r: Request| {
            a2.lock().unwrap().push(r.clone());
            match r.cmd.as_str() {
                "state" => Ok(json!({"file": "g.isoline", "dirty": false, "counter": 7})),
                "text" => Ok(json!({"text": "param k = 2\nout k = k\n", "revision": 3})),
                "save" => Ok(json!({"file": "g.isoline", "saved": true})),
                "edit" => Ok(
                    json!({"edits": [{"op": "set", "label": format!("{}: set k", r.actor()), "note": ""}],
                    "changed_text": true}),
                ),
                "mark" => Ok(json!({"mark": {"id": 4, "actor": r.actor()}})),
                "toast" | "gpu-reset" => Ok(json!({})),
                "snapshot" => Ok(json!({"path": png.to_string_lossy()})),
                _ => Err(Error::new("not_found", "no such node")),
            }
        }),
    );
    let server = Server::start(session, core.clone()).unwrap();
    Editor {
        dir,
        asked,
        _core: core,
        _server: server,
    }
}

#[test]
fn session_tools_reach_the_editor_as_the_client() {
    let e = editor("session");
    let mut child = Command::new(env!("CARGO_BIN_EXE_isoline"))
        .arg("mcp")
        .env("ISOLINE_SESSION_DIR", e.dir.join("sessions"))
        .current_dir(&e.dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut w = child.stdin.take().unwrap();
    let mut r = BufReader::new(child.stdout.take().unwrap());
    let mut ask = |msg: Value| -> Option<Value> {
        writeln!(w, "{msg}").unwrap();
        w.flush().unwrap();
        let id = msg.get("id")?.clone();
        loop {
            let mut line = String::new();
            assert!(r.read_line(&mut line).unwrap() > 0, "hung up on {msg}");
            let v: Value = serde_json::from_str(&line).unwrap();
            if v.get("id") == Some(&id) {
                return Some(v);
            }
        }
    };
    // A client name that needs cleaning up before it can be an `--as`.
    ask(initialize(1, "claude\tcode\n")).unwrap();
    ask(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));

    let s = ask(call(2, "session_state", json!({}))).unwrap();
    assert_eq!(s["result"]["structuredContent"]["counter"], 7, "{s}");
    let m = ask(call(
        3,
        "session_mark",
        json!({"names": ["k"], "label": "here"}),
    ))
    .unwrap();
    assert_eq!(
        m["result"]["structuredContent"]["mark"]["actor"], "claude code",
        "{m}"
    );
    let m = ask(call(
        4,
        "session_mark",
        json!({"names": ["k"], "as": "reviewer"}),
    ))
    .unwrap();
    assert_eq!(
        m["result"]["structuredContent"]["mark"]["actor"], "reviewer",
        "{m}"
    );
    let l = ask(call(
        5,
        "graph_set",
        json!({"file": "g.isoline", "dst": "k", "value": "5", "live": true}),
    ))
    .unwrap();
    assert_eq!(l["result"]["isError"], false, "{l}");
    assert_eq!(
        l["result"]["structuredContent"]["edits"][0]["label"], "claude code: set k",
        "{l}"
    );
    let g = ask(call(6, "session_gpu_reset", json!({}))).unwrap();
    assert_eq!(g["result"]["isError"], false, "{g}");
    let ev = ask(call(7, "session_events", json!({"since": 7, "wait": 0.2}))).unwrap();
    assert_eq!(ev["result"]["isError"], false, "{ev}");
    // The snapshot comes back as an image too.
    let sn = ask(call(8, "session_snapshot", json!({"what": "preview"}))).unwrap();
    let content = sn["result"]["content"].as_array().unwrap();
    assert_eq!(content[1]["type"], "image", "{sn}");
    assert_eq!(content[1]["mimeType"], "image/png", "{sn}");
    assert_eq!(content[1]["data"], "iVBORw0KGgpmYWtl", "{sn}");
    // check, on the live buffer; save.
    let c = ask(call(10, "check", json!({"live": true, "seams": true}))).unwrap();
    assert_eq!(c["result"]["isError"], false, "{c}");
    assert_eq!(c["result"]["structuredContent"]["live"], true, "{c}");
    assert_eq!(c["result"]["structuredContent"]["errors"], 0, "{c}");
    let s = ask(call(11, "session_save", json!({}))).unwrap();
    assert_eq!(s["result"]["structuredContent"]["saved"], true, "{s}");
    let t = ask(call(
        12,
        "graph_text",
        json!({"file": "g.isoline", "live": true}),
    ))
    .unwrap();
    assert_eq!(t["result"]["structuredContent"]["revision"], 3, "{t}");
    // An error from the editor carries its code.
    let f = ask(call(9, "session_focus", json!({"name": "nope"}))).unwrap();
    assert_eq!(f["result"]["isError"], true, "{f}");
    assert_eq!(f["result"]["structuredContent"]["code"], "not_found", "{f}");

    drop(w);
    let _ = child.wait();
    let asked = e.asked.lock().unwrap();
    let marks: Vec<_> = asked
        .iter()
        .filter(|q| q.cmd == "mark")
        .map(|q| q.actor().to_string())
        .collect();
    assert_eq!(marks, ["claude code", "reviewer"]);
    let saves: Vec<_> = asked
        .iter()
        .filter(|q| q.cmd == "save")
        .map(|q| q.actor().to_string())
        .collect();
    assert_eq!(saves, ["claude code"]);
}
