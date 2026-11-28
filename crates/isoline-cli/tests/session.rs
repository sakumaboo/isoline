//! `isoline session` and `graph … --live` end to end (#104): the binary,
//! a session file in a scratch directory, and a stand-in editor listening
//! on a real named pipe / Unix socket. It records what it is asked and
//! answers like the editor does (the editor's own side runs headless in
//! its crate's tests).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use isoline_session::dir::new_session;
use isoline_session::server::Server;
use isoline_session::{Core, Error, EventLog, Request};
use serde_json::{Value, json};

struct Editor {
    dir: PathBuf,
    file: PathBuf,
    asked: Arc<Mutex<Vec<Request>>>,
    core: Core,
    _server: Server,
}

fn editor(test: &str) -> Editor {
    let dir =
        std::env::temp_dir().join(format!("isoline-cli-session-{}-{test}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("g.isoline");
    std::fs::write(&file, "param k = 2\nout k = k\n").unwrap();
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
                "state" => Ok(json!({"file": "g.isoline", "dirty": true, "mode": "normal",
                    "focus": "canvas", "revision": 3, "counter": 0,
                    "selection": {"nodes": ["k"]}, "code": {"cursor": {"line": 1, "col": 1}},
                    "permission": "edit"})),
                "text" => Ok(json!({"text": "param k = 5\nout k = k\n", "revision": 3})),
                "edit" => Ok(
                    json!({"edits": [{"op": "set", "label": format!("{}: x", r.actor()), "note": ""}],
                    "changed_text": true}),
                ),
                "select" => Ok(json!({"selection": r.args["nodes"]})),
                "mark" => Ok(json!({"mark": {"id": 4, "actor": r.actor()}})),
                "toast" => Ok(json!({})),
                "snapshot" => Ok(json!({"path": r.args["out"]})),
                _ => Err(Error::new("conflict", "the user is typing")),
            }
        }),
    );
    let server = Server::start(session, core.clone()).unwrap();
    Editor {
        dir,
        file,
        asked,
        core,
        _server: server,
    }
}

fn isoline(e: &Editor, args: &[&str]) -> (i32, String, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_isoline"))
        .env("NO_COLOR", "1")
        .env("ISOLINE_SESSION_DIR", e.dir.join("sessions"))
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

fn p(f: &Path) -> &str {
    f.to_str().unwrap()
}

#[test]
fn session_commands_reach_the_editor() {
    let e = editor("cmds");
    let (code, out, _) = isoline(&e, &["session", "ls"]);
    assert_eq!(code, 0);
    assert!(
        out.contains("g.isoline") && out.contains("[+]") && out.contains("edit"),
        "{out}"
    );

    let (code, out, _) = isoline(&e, &["session", "state", "--json"]);
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["selection"]["nodes"][0], "k");
    let (_, out, _) = isoline(&e, &["session", "state"]);
    assert!(
        out.contains("mode normal") && out.contains("selection: k"),
        "{out}"
    );

    let (code, out, _) = isoline(&e, &["session", "select", "k", "out:k"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("selected k, out:k"), "{out}");

    let (code, _, _) = isoline(
        &e,
        &[
            "session", "mark", "--code", "1:1-1:6", "--label", "here", "--ttl", "10",
        ],
    );
    assert_eq!(code, 0);
    let snap = e.dir.join("shot.png");
    let (code, out, _) = isoline(&e, &["session", "snapshot", "canvas", "--out", p(&snap)]);
    assert_eq!(code, 0);
    assert!(out.trim().ends_with("shot.png"), "{out}");

    // A refusal: exit 1, the message on stderr, the response with --json.
    let (code, _, err) = isoline(&e, &["session", "mode", "normal"]);
    assert_eq!(code, 1);
    assert!(err.contains("the user is typing"), "{err}");
    let (code, out, _) = isoline(&e, &["session", "mode", "normal", "--json"]);
    assert_eq!(code, 1);
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap()["error"]["code"],
        "conflict"
    );

    let asked = e.asked.lock().unwrap();
    let mark = asked.iter().find(|r| r.cmd == "mark").unwrap();
    assert_eq!(mark.args["code"], json!({"from": [1, 1], "to": [1, 6]}));
    assert_eq!(mark.args["ttl"], 10.0);
    let snap_req = asked.iter().find(|r| r.cmd == "snapshot").unwrap();
    assert!(Path::new(snap_req.args["out"].as_str().unwrap()).is_absolute());
    // By default a snapshot waits for the bake of the latest edit (#139).
    assert_eq!(snap_req.args["wait"], 30.0);
    drop(asked);
    let (code, _, _) = isoline(&e, &["session", "snapshot", "preview", "--wait", "0"]);
    assert_eq!(code, 0);
    let (code, _, err) = isoline(&e, &["session", "snapshot", "preview", "--wait", "-1"]);
    assert_eq!(code, 2, "{err}");
    let (code, _, err) = isoline(&e, &["session", "snapshot", "node"]);
    assert_eq!(code, 2, "{err}");
    assert!(
        err.contains("name the node: `isoline session snapshot node NAME`"),
        "{err}"
    );
    let asked = e.asked.lock().unwrap();
    let waits: Vec<&Value> = asked
        .iter()
        .filter(|r| r.cmd == "snapshot")
        .map(|r| &r.args["wait"])
        .collect();
    assert_eq!(waits, [&json!(30.0), &json!(0.0)]);
}

#[test]
fn access_off_is_not_no_editor() {
    let dir = std::env::temp_dir().join(format!("isoline-cli-session-{}-off", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let sessions = dir.join("sessions");
    let run = |args: &[&str]| {
        let o = Command::new(env!("CARGO_BIN_EXE_isoline"))
            .env("NO_COLOR", "1")
            .env("ISOLINE_SESSION_DIR", &sessions)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        (
            o.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&o.stdout).into_owned(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        )
    };
    let (code, _, err) = run(&["session", "state"]);
    assert_eq!(code, 3);
    assert!(err.contains("no running editor"), "{err}");
    // An editor with access off leaves a marker, not a session.
    let marker =
        isoline_session::dir::OffMarker::write(&sessions, Some(Path::new("g.isoline"))).unwrap();
    let (code, _, err) = run(&["session", "state"]);
    assert_eq!(code, 3);
    assert!(
        err.contains("external access is off") && err.contains("status bar"),
        "{err}"
    );
    let (code, out, _) = run(&["session", "select", "k", "--json"]);
    assert_eq!(code, 3);
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["error"]["code"], "access_off", "{v}");
    let (_, out, _) = run(&["session", "ls"]);
    assert!(out.contains("g.isoline") && out.contains("off"), "{out}");
    drop(marker);
    let (_, _, err) = run(&["session", "state"]);
    assert!(err.contains("no running editor"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn graph_live_goes_through_the_editor() {
    let e = editor("live");
    let disk = std::fs::read_to_string(&e.file).unwrap();
    // Queries read the buffer, not the file.
    let (code, out, _) = isoline(&e, &["graph", "node", p(&e.file), "k", "--live", "--json"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("param k = 5"), "{out}");
    // An edit is sent, as JSON edits; the file is not touched.
    let (code, _, err) = isoline(&e, &["graph", "set", p(&e.file), "k.value", "4", "--live"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        err.contains("external: x") && err.contains("one undo step"),
        "{err}"
    );
    assert_eq!(std::fs::read_to_string(&e.file).unwrap(), disk);
    let edit = e
        .asked
        .lock()
        .unwrap()
        .iter()
        .find(|r| r.cmd == "edit")
        .cloned()
        .unwrap();
    assert_eq!(
        edit.args["edits"],
        json!([{"op": "set", "to": "k.value", "value": "4"}])
    );
    assert_eq!(edit.actor, None, "no --as: no \"as\" field");
    // --dry-run --live diffs against the buffer.
    let (code, out, _) = isoline(
        &e,
        &[
            "graph",
            "rename",
            p(&e.file),
            "k",
            "kk",
            "--live",
            "--dry-run",
        ],
    );
    assert_eq!(code, 0);
    assert!(out.contains("+param kk = 5"), "{out}");
    // Read-only: the edit is refused with the editor's reason.
    e.core.set_permission(isoline_session::Permission::ReadOnly);
    let (code, _, err) = isoline(&e, &["graph", "rm", p(&e.file), "k", "--live"]);
    assert_eq!(code, 1);
    assert!(err.contains("read-only"), "{err}");
    // No editor has this file open.
    let other = e.dir.join("other.isoline");
    std::fs::write(&other, "param a = 1\n").unwrap();
    let (code, _, err) = isoline(&e, &["graph", "rm", p(&other), "a", "--live"]);
    assert_eq!(code, 3);
    assert!(err.contains("no running editor has"), "{err}");
}

#[test]
fn as_names_the_caller() {
    let e = editor("as");
    // A live edit, a mark and a toast carry the name.
    let (code, _, err) = isoline(
        &e,
        &[
            "graph",
            "set",
            p(&e.file),
            "k.value",
            "4",
            "--live",
            "--as",
            "claude",
        ],
    );
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("claude: x"), "{err}");
    let (code, out, _) = isoline(
        &e,
        &[
            "session", "mark", "k", "--label", "look", "--as", "ci", "--json",
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap()["mark"]["actor"],
        "ci"
    );
    let (code, _, _) = isoline(&e, &["session", "toast", "done", "--as", "my script"]);
    assert_eq!(code, 0);
    let (code, _, _) = isoline(&e, &["session", "toast", "plain"]);
    assert_eq!(code, 0);
    // Every session command takes --as (#139).
    let (code, _, err) = isoline(&e, &["session", "select", "k", "--as", "claude"]);
    assert_eq!(code, 0, "{err}");
    let (code, _, err) = isoline(&e, &["session", "state", "--as", "claude"]);
    assert_eq!(code, 0, "{err}");
    {
        let asked = e.asked.lock().unwrap();
        let by = |cmd: &str| -> Vec<Option<String>> {
            asked
                .iter()
                .filter(|r| r.cmd == cmd)
                .map(|r| r.actor.clone())
                .collect()
        };
        assert_eq!(by("edit"), [Some("claude".to_string())]);
        assert_eq!(by("mark"), [Some("ci".to_string())]);
        assert_eq!(by("toast"), [Some("my script".to_string()), None]);
        assert_eq!(by("select"), [Some("claude".to_string())]);
        assert_eq!(by("state"), [Some("claude".to_string())]);
    }

    // A bad name: exit 2 with a clear message, or a JSON error with --json;
    // nothing reaches the editor.
    let before = e.asked.lock().unwrap().len();
    let long = "x".repeat(33);
    for bad in ["", "two\nlines", "tab\there", "user", long.as_str()] {
        let (code, _, err) = isoline(&e, &["session", "toast", "hi", "--as", bad]);
        assert_eq!(code, 2, "{bad:?}: {err}");
        assert!(err.contains("--as"), "{bad:?}: {err}");
        let (code, out, _) = isoline(&e, &["session", "mark", "k", "--as", bad, "--json"]);
        assert_eq!(code, 2, "{bad:?}: {out}");
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], false);
        assert_eq!(v["error"]["code"], "usage", "{v}");
        assert!(
            v["error"]["message"]
                .as_str()
                .unwrap()
                .starts_with("--as: "),
            "{v}"
        );
        let (code, out, _) = isoline(
            &e,
            &[
                "graph",
                "set",
                p(&e.file),
                "k.value",
                "4",
                "--live",
                "--as",
                bad,
                "--json",
            ],
        );
        assert_eq!(code, 2, "{bad:?}: {out}");
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], false);
        assert!(v["message"].as_str().unwrap().starts_with("--as: "), "{v}");
    }
    let (_, _, err) = isoline(&e, &["session", "toast", "hi", "--as", "two\nlines"]);
    assert!(
        err.contains("U+000A") && err.contains("no newlines"),
        "{err}"
    );
    assert_eq!(e.asked.lock().unwrap().len(), before);

    // --as needs --live on a graph edit.
    let (code, _, err) = isoline(
        &e,
        &["graph", "set", p(&e.file), "k.value", "4", "--as", "x"],
    );
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("--live"), "{err}");
}
