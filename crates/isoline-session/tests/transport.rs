//! The endpoint end to end: a server on a real named pipe / Unix socket,
//! found through its session file, answering the client (#104).

use std::sync::Arc;
use std::time::Duration;

use isoline_session::dir::{new_session, read_all};
use isoline_session::server::Server;
use isoline_session::{Core, EventLog, Request, client};
use serde_json::json;

#[test]
fn a_client_finds_and_talks_to_a_server() {
    let d = std::env::temp_dir().join(format!("isoline-transport-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let session = new_session(&d, Some(std::path::Path::new("graph.isoline")));
    let events = Arc::new(EventLog::default());
    let core = Core::new(
        session.token.clone(),
        json!({"pid": session.pid}),
        events.clone(),
        Arc::new(|r: Request| Ok(json!({"echo": r.cmd, "args": r.args}))),
    );
    let server = Server::start(session.clone(), core.clone()).unwrap();

    let found = client::live(&d);
    assert_eq!(found.len(), 1);
    let s = &found[0];
    assert!(s.file.as_ref().unwrap().ends_with("graph.isoline"));
    let r = client::send(s, &Request::new("state", json!({"x": 1}))).unwrap();
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["echo"], "state");
    assert_eq!(r["args"]["x"], 1);

    // A wrong token is refused at the endpoint too.
    let mut forged = s.clone();
    forged.token = "0".repeat(32);
    let r = client::send(&forged, &Request::new("state", json!({}))).unwrap();
    assert_eq!(r["error"]["code"], "token", "{r}");

    // A long poll is answered when an event comes, while other requests
    // still go through.
    let s2 = s.clone();
    let poll = std::thread::spawn(move || {
        client::send(
            &s2,
            &Request::new("events", json!({"since": 0, "wait": 10})),
        )
        .unwrap()
    });
    std::thread::sleep(Duration::from_millis(100));
    let r = client::send(s, &Request::new("hello", json!({}))).unwrap();
    assert_eq!(r["counter"], 0);
    events.push("saved", None, json!({}));
    let r = poll.join().unwrap();
    assert_eq!(r["events"][0]["kind"], "saved", "{r}");

    // Read-only: queries still work, control is refused.
    core.set_permission(isoline_session::Permission::ReadOnly);
    assert_eq!(
        client::send(s, &Request::new("state", json!({}))).unwrap()["ok"],
        true
    );
    let r = client::send(s, &Request::new("select", json!({}))).unwrap();
    assert_eq!(r["error"]["code"], "permission");

    // Dropping the server removes the session file; a stale file is pruned.
    drop(server);
    assert!(read_all(&d).is_empty());
    session.write().unwrap();
    assert!(client::live(&d).is_empty());
    assert!(read_all(&d).is_empty());
    let _ = std::fs::remove_dir_all(&d);
}
