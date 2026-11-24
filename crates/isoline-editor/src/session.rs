//! The editor's side of the live session (#104, #122, docs/reference/session-protocol.md):
//! what an external program (a script, an agent, …) reaches with
//! `isoline session …` and `isoline graph … --live`.
//!
//! Window-free, so it runs headless in tests:
//!
//! - [`Agent`] owns the endpoint ([`isoline_session::server::Server`]), the
//!   event log, the marks and toasts, and runs every command through
//!   [`Agent::handle`] against a [`Host`];
//! - [`Host`] is what a command needs from the editor: the buffer, the
//!   user's INSERT selection, a labelled undo step, the view and its
//!   controls. `App` implements it on the UI thread; [`Headless`] (tests)
//!   implements it over a [`Document`] and a [`History`] with no window;
//! - live edits run `isoline graph`'s own edit code
//!   ([`isoline_cli::cmd::graph::edit::apply`]): validated exactly like a CLI
//!   edit, then refused if they touch the lines the user is typing in
//!   ([`crate::reload::touches`]).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use isoline_cli::cmd::graph::edit::{self, Edit, Refused};
use isoline_cli::cmd::graph::{model::Model, query};
use isoline_session::dir::Session;
use isoline_session::server::Server;
use isoline_session::{Core, Error, EventLog, Permission, Reply, Request};
use serde_json::{Value, json};

/// How long a server thread waits for the UI thread to answer.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(15);

/// How long the status bar shows a caller as connected after its last
/// request.
pub const CONNECTED_FOR: Duration = Duration::from_secs(30);

/// The storage key of the permission (eframe's per-user storage).
pub const STORAGE_KEY: &str = "isoline-agent-permission";

/// A request from a server thread, with where its answer goes.
pub struct Pending {
    pub req: Request,
    pub reply: Sender<Reply>,
}

/// What an external program pointed out: nodes or a code range, outlined
/// in the session colour with a label.
#[derive(Clone, Debug, PartialEq)]
pub struct Mark {
    pub id: u64,
    pub target: Target,
    pub label: String,
    /// Who made it: the request's `--as` name, else `external`.
    pub actor: String,
    pub until: Option<Instant>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Nodes(Vec<String>),
    /// Lines and columns, 1-based, `from` to `to` (exclusive column).
    Code {
        from: (usize, usize),
        to: (usize, usize),
    },
}

impl Mark {
    /// What the editor draws by the mark: `actor: label`, or the actor.
    pub fn caption(&self) -> String {
        if self.label.is_empty() {
            self.actor.clone()
        } else {
            format!("{}: {}", self.actor, self.label)
        }
    }

    pub fn to_json(&self) -> Value {
        let mut v = json!({"id": self.id, "label": self.label, "actor": self.actor});
        match &self.target {
            Target::Nodes(n) => v["nodes"] = json!(n),
            Target::Code { from, to } => {
                v["code"] = json!({"from": [from.0, from.1], "to": [to.0, to.1]})
            }
        }
        if let Some(u) = self.until {
            v["ttl"] = json!(u.saturating_duration_since(Instant::now()).as_secs_f64());
        }
        v
    }
}

/// What the editor looks like this frame, for the events diff.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Observed {
    pub selection: Vec<String>,
    pub mode: &'static str,
    pub focus: &'static str,
    pub text_hash: u64,
}

/// What a command needs from the editor.
pub trait Host {
    /// The buffer and the file it belongs to.
    fn buffer(&self) -> (&str, Option<&Path>);
    /// The bytes of the buffer the user is typing in: INSERT's selection,
    /// or its cursor (protecting that line); `None` in NORMAL.
    fn typing(&self) -> Option<(usize, usize)>;
    /// Replace the buffer as one undo step labelled `label`, keeping the
    /// user's cursor on the same text.
    fn agent_edit(&mut self, text: String, label: String);
    /// `session state`'s view fields: mode, focus, selection, hover, code
    /// cursor, node editors, zoom and visible rectangle, nodes on screen,
    /// preview, diagnostics.
    fn view(&self) -> Value;
    /// `select`, `focus`, `frame`, `open`, `preview`, `cursor`, `mode`,
    /// `gpu-reset`.
    fn control(&mut self, req: &Request) -> Reply;
    /// `snapshot` to `out`: the answer now, or `None` when the host
    /// answers through `reply` later (a screenshot takes a frame).
    fn snapshot(&mut self, req: &Request, out: PathBuf, reply: &Sender<Reply>) -> Option<Reply>;
    /// Show a short message.
    fn toast(&mut self, text: &str);
}

/// The session state the editor keeps.
#[derive(Default)]
pub struct Agent {
    pub events: Arc<EventLog>,
    core: Option<Core>,
    server: Option<Server>,
    rx: Option<Receiver<Pending>>,
    /// The listen error, shown in the status bar's tooltip.
    pub error: Option<String>,
    pub marks: Vec<Mark>,
    next_mark: u64,
    /// The last frame's observation.
    seen: Option<Observed>,
    /// The text revision: bumped on every change of the buffer's text.
    pub revision: u64,
    /// The hash of a text a live edit (or a reload, or the user's undo) is
    /// about to make, and who made it: the next text change with that hash
    /// is theirs.
    expect: Option<(u64, Expect)>,
    /// When the last request came.
    pub last_request: Option<Instant>,
    pub perm: Permission,
    shots: u64,
}

/// Who makes an expected text change.
#[derive(Clone, Debug, PartialEq)]
enum Expect {
    /// A reload: no `edit` event.
    Reload,
    /// An `edit` event by `actor` (`user`, or the caller's name), with the
    /// undo label.
    Edit { actor: String, label: String },
}

/// The content hash of a text.
pub fn hash(text: &str) -> u64 {
    crate::reload::hash(text)
}

impl Agent {
    /// Start listening (unless `perm` is off), for the editor of `file`.
    /// `wake` asks the UI thread for a frame.
    pub fn start(
        &mut self,
        perm: Permission,
        file: Option<&Path>,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) {
        self.perm = perm;
        self.stop();
        if perm == Permission::Off {
            return;
        }
        match isoline_session::dir::dir() {
            Ok(d) => {
                let session = isoline_session::dir::new_session(&d, file);
                if let Err(e) = self.listen(session, wake) {
                    self.error = Some(e.to_string());
                }
            }
            Err(e) => self.error = Some(e),
        }
    }

    /// Listen as `session`.
    pub fn listen(
        &mut self,
        session: Session,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> std::io::Result<()> {
        let (tx, rx) = std::sync::mpsc::channel::<Pending>();
        let tx = std::sync::Mutex::new(tx);
        let handler: isoline_session::Handler = Arc::new(move |req: Request| {
            let (rtx, rrx) = std::sync::mpsc::channel();
            tx.lock()
                .unwrap()
                .send(Pending { req, reply: rtx })
                .map_err(|_| Error::new("gone", "the editor is closing"))?;
            wake();
            rrx.recv_timeout(ANSWER_TIMEOUT)
                .map_err(|_| Error::new("busy", "the editor did not answer in time"))?
        });
        let info = json!({
            "pid": session.pid,
            "file": session.file.as_ref().map(|f| f.to_string_lossy().into_owned()),
            "editor": env!("CARGO_PKG_VERSION"),
        });
        let core = Core::new(session.token.clone(), info, self.events.clone(), handler);
        core.set_permission(self.perm);
        self.server = Some(Server::start(session, core.clone())?);
        self.core = Some(core);
        self.rx = Some(rx);
        self.error = None;
        Ok(())
    }

    /// Stop listening: the session file goes.
    pub fn stop(&mut self) {
        self.server = None;
        self.core = None;
        self.rx = None;
    }

    /// The editor opened another file.
    pub fn set_file(&mut self, file: Option<&Path>) {
        if let Some(s) = &mut self.server
            && let Err(e) = s.set_file(file)
        {
            self.error = Some(e.to_string());
        }
        self.events.push(
            "opened",
            Some("user"),
            json!({"file": file.map(|f| f.to_string_lossy().into_owned())}),
        );
    }

    pub fn session(&self) -> Option<&Session> {
        self.server.as_ref().map(|s| &s.session)
    }

    /// Change what external programs may do. `Off` stops listening; leaving `Off`
    /// starts again (a new token).
    pub fn set_permission(
        &mut self,
        perm: Permission,
        file: Option<&Path>,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) {
        let was = self.perm;
        self.perm = perm;
        if let Some(c) = &self.core {
            c.set_permission(perm);
        }
        self.events.push(
            "permission",
            Some("user"),
            json!({"permission": perm.name()}),
        );
        if perm == Permission::Off {
            self.stop();
        } else if was == Permission::Off || self.server.is_none() {
            self.start(perm, file, wake);
        }
    }

    /// The requests waiting for the UI thread.
    pub fn take_pending(&mut self) -> Vec<Pending> {
        match &self.rx {
            Some(rx) => rx.try_iter().collect(),
            None => Vec::new(),
        }
    }

    /// Whether an external program spoke recently.
    pub fn connected(&self) -> bool {
        self.last_request
            .is_some_and(|t| t.elapsed() < CONNECTED_FOR)
    }

    /// Run one pending request against `host` and answer it (now, or later
    /// through the host for a screenshot).
    pub fn serve(&mut self, host: &mut dyn Host, p: Pending) {
        if let Some(r) = self.handle(host, &p.req, &p.reply) {
            let _ = p.reply.send(r);
        }
    }

    /// Run `req` (already past the token and permission checks).
    pub fn handle(
        &mut self,
        host: &mut dyn Host,
        req: &Request,
        reply: &Sender<Reply>,
    ) -> Option<Reply> {
        self.last_request = Some(Instant::now());
        self.expire();
        Some(match req.cmd.as_str() {
            "state" => Ok(self.state(host)),
            "text" => {
                let (text, path) = host.buffer();
                Ok(json!({
                    "text": text,
                    "file": path.map(|p| p.to_string_lossy().into_owned()),
                    "revision": self.revision,
                }))
            }
            "edit" => self.edit(host, req),
            "mark" => self.mark(req),
            "unmark" => self.unmark(req),
            "toast" => match req.str("text") {
                Some(t) if !t.trim().is_empty() => {
                    let actor = req.actor();
                    host.toast(&format!("{actor}: {t}"));
                    self.events.push("toast", Some(actor), json!({"text": t}));
                    Ok(json!({}))
                }
                _ => Err(Error::usage("toast needs \"text\"")),
            },
            "snapshot" => {
                let out = match req.str("out") {
                    Some(p) => PathBuf::from(p),
                    None => {
                        self.shots += 1;
                        std::env::temp_dir().join(format!(
                            "isoline-snapshot-{}-{}.png",
                            std::process::id(),
                            self.shots
                        ))
                    }
                };
                return host.snapshot(req, out, reply);
            }
            _ => host.control(req),
        })
    }

    fn state(&self, host: &dyn Host) -> Value {
        let (_, path) = host.buffer();
        let mut v = host.view();
        v["file"] = json!(path.map(|p| p.to_string_lossy().into_owned()));
        v["revision"] = json!(self.revision);
        v["counter"] = json!(self.events.counter());
        v["permission"] = json!(self.perm.name());
        v["marks"] = json!(self.marks.iter().map(Mark::to_json).collect::<Vec<_>>());
        v
    }

    /// `edit`: `{"edits": [...]}` as `graph apply` reads them, optionally
    /// `"revision"` (refused if the buffer changed since).
    fn edit(&mut self, host: &mut dyn Host, req: &Request) -> Reply {
        let list = match req.args.get("edits") {
            Some(Value::Array(a)) => a
                .iter()
                .enumerate()
                .map(|(i, e)| Edit::from_json(e).map_err(|m| format!("edit {}: {m}", i + 1)))
                .collect::<Result<Vec<_>, _>>()
                .map_err(Error::usage)?,
            _ => return Err(Error::usage("edit needs \"edits\": [...]")),
        };
        if list.is_empty() {
            return Err(Error::usage("no edits"));
        }
        if let Some(r) = req.args.get("revision").and_then(Value::as_u64)
            && r != self.revision
        {
            return Err(Error::new(
                "stale",
                format!(
                    "the buffer changed since revision {r} (now {}); look again",
                    self.revision
                ),
            ));
        }
        let (text, path) = host.buffer();
        let (text, path) = (text.to_string(), path.map(Path::to_path_buf));
        let shown = path
            .as_deref()
            .map_or("untitled.isoline".to_string(), |p| p.display().to_string());
        let applied = match edit::apply(&text, path.as_deref(), &list) {
            Ok(a) => a,
            Err(Refused::Edit { index, op, message }) => {
                let msg = if list.len() > 1 {
                    format!("edit {} ({op}): {message}; nothing changed", index + 1)
                } else {
                    format!("{message}; nothing changed")
                };
                let code = edit::refusal_code(&message);
                return Err(Error::new(code, msg).with(json!({"edit": index, "op": op})));
            }
            Err(Refused::Errors { text: bad }) => {
                let m = Model::new(bad, path.as_deref());
                return Err(
                    Error::new("refused", "the result would not compile; nothing changed")
                        .with(json!({"diagnostics": query::diagnostics_json(&m, &shown)})),
                );
            }
        };
        if let Some(range) = host.typing()
            && crate::reload::touches(&text, &applied.text, range)
        {
            let (l1, _) = crate::doc::line_col(&text, range.0.min(range.1));
            let (l2, _) = crate::doc::line_col(&text, range.0.max(range.1));
            let lines = if l1 == l2 {
                format!("line {l1}")
            } else {
                format!("lines {l1}-{l2}")
            };
            return Err(Error::new(
                "conflict",
                format!(
                    "the user is typing on {lines} and the edit changes it; nothing changed (try again once they are back in NORMAL)"
                ),
            )
            .with(json!({"lines": [l1, l2]})));
        }
        let summary = applied
            .steps
            .iter()
            .map(|s| s.label.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let label = format!("{}: {summary}", req.actor());
        let changed = applied.text != text;
        if changed {
            self.expect = Some((
                hash(&applied.text),
                Expect::Edit {
                    actor: req.actor().to_string(),
                    label: label.clone(),
                },
            ));
            host.agent_edit(applied.text.clone(), label.clone());
        }
        let mut v = edit::applied_json(&applied, &shown, false, None);
        v.as_object_mut().map(|o| o.remove("written"));
        v.as_object_mut().map(|o| o.remove("schema"));
        v["label"] = json!(label);
        v["changed"] = json!(applied.changed);
        v["changed_text"] = json!(changed);
        let m = Model::new(applied.text, path.as_deref());
        v["diagnostics"] = json!(query::diagnostics_json(&m, &shown));
        Ok(v)
    }

    fn mark(&mut self, req: &Request) -> Reply {
        let label = req.str("label").unwrap_or("").to_string();
        let nodes = req.strs("nodes");
        let target = match req.args.get("code") {
            Some(c) => {
                let pt = |k: &str| -> Option<(usize, usize)> {
                    let a = c.get(k)?.as_array()?;
                    Some((a.first()?.as_u64()? as usize, a.get(1)?.as_u64()? as usize))
                };
                match (pt("from"), pt("to")) {
                    (Some(from), Some(to)) if from.0 >= 1 && to >= from => {
                        Target::Code { from, to }
                    }
                    _ => {
                        return Err(Error::usage(
                            "\"code\" is {\"from\": [line, col], \"to\": [line, col]}, 1-based, in order",
                        ));
                    }
                }
            }
            None if !nodes.is_empty() => Target::Nodes(nodes),
            None => return Err(Error::usage("mark needs \"nodes\" or \"code\"")),
        };
        let until = req
            .args
            .get("ttl")
            .and_then(Value::as_f64)
            .filter(|t| *t > 0.0)
            .map(|t| Instant::now() + Duration::from_secs_f64(t.min(86_400.0)));
        self.next_mark += 1;
        let m = Mark {
            id: self.next_mark,
            target,
            label,
            actor: req.actor().to_string(),
            until,
        };
        let v = m.to_json();
        self.events
            .push("mark", Some(req.actor()), json!({"mark": v.clone()}));
        self.marks.push(m);
        Ok(json!({"mark": v}))
    }

    fn unmark(&mut self, req: &Request) -> Reply {
        let before = self.marks.len();
        match req.args.get("id") {
            None => self.marks.clear(),
            Some(Value::String(s)) if s == "all" => self.marks.clear(),
            Some(v) => {
                let id = v
                    .as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                    .ok_or_else(|| Error::usage("\"id\" is a mark id or \"all\""))?;
                if !self.marks.iter().any(|m| m.id == id) {
                    return Err(Error::not_found(format!("no mark {id}")));
                }
                self.marks.retain(|m| m.id != id);
            }
        }
        Ok(json!({"removed": before - self.marks.len()}))
    }

    /// Drop marks past their time.
    pub fn expire(&mut self) {
        let now = Instant::now();
        self.marks.retain(|m| m.until.is_none_or(|u| u > now));
    }

    /// The next text change to `text` is the user's undo or redo, labelled
    /// `label`.
    pub fn expect_user(&mut self, text: &str, label: String) {
        self.expect = Some((
            hash(text),
            Expect::Edit {
                actor: "user".into(),
                label,
            },
        ));
    }

    /// The next text change to `text` was a reload, not the user's typing.
    pub fn expect_reload(&mut self, text: &str) {
        self.expect = Some((hash(text), Expect::Reload));
    }

    /// Compare this frame with the last; push the events that differ.
    pub fn observe(&mut self, now: Observed) {
        let Some(seen) = self.seen.replace(now.clone()) else {
            return;
        };
        if now.text_hash != seen.text_hash {
            self.revision += 1;
            match self.expect.take() {
                Some((h, Expect::Reload)) if h == now.text_hash => {}
                Some((h, Expect::Edit { actor, label })) if h == now.text_hash => {
                    self.events.push(
                        "edit",
                        Some(&actor),
                        json!({"revision": self.revision, "label": label}),
                    );
                }
                _ => {
                    self.events
                        .push("edit", Some("user"), json!({"revision": self.revision}));
                }
            }
        }
        if now.selection != seen.selection {
            self.events
                .push("selection", None, json!({"nodes": now.selection}));
        }
        if now.mode != seen.mode {
            self.events.push("mode", None, json!({"mode": now.mode}));
        }
        if now.focus != seen.focus {
            self.events.push("focus", None, json!({"pane": now.focus}));
        }
    }
}

#[cfg(test)]
pub mod headless {
    //! A [`Host`] with no window: the editor's document, undo history and
    //! the view state a command touches.

    use super::*;
    use crate::doc::Document;
    use crate::history::{History, Snapshot};

    pub struct Headless {
        pub doc: Document,
        pub history: History,
        pub cursor: usize,
        /// INSERT's selection (bytes); `None` in NORMAL.
        pub insert: Option<(usize, usize)>,
        pub selection: Vec<String>,
        pub toasts: Vec<String>,
        pub framed: Vec<String>,
    }

    impl Headless {
        pub fn new(text: &str) -> Headless {
            // One directory per rig: tests run in parallel, and a shared
            // file could be read while another test rewrites it.
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let d = std::env::temp_dir().join(format!(
                "isoline-headless-{}-{n}-{}",
                std::process::id(),
                hash(text)
            ));
            std::fs::create_dir_all(&d).unwrap();
            let p = d.join("g.isoline");
            std::fs::write(&p, text).unwrap();
            Headless {
                doc: Document::open(&p, 64).unwrap(),
                history: History::default(),
                cursor: 0,
                insert: None,
                selection: Vec::new(),
                toasts: Vec::new(),
                framed: Vec::new(),
            }
        }

        pub fn observed(&self) -> Observed {
            Observed {
                selection: self.selection.clone(),
                mode: if self.insert.is_some() {
                    "insert"
                } else {
                    "normal"
                },
                focus: if self.insert.is_some() {
                    "code"
                } else {
                    "canvas"
                },
                text_hash: hash(&self.doc.text),
            }
        }

        pub fn undo(&mut self) -> Option<String> {
            let cur = Snapshot {
                text: self.doc.text.clone(),
                cursor: self.cursor,
            };
            let r = self.history.undo(cur)?;
            self.doc.text = r.state.text;
            self.doc.changed();
            r.label
        }
    }

    impl Host for Headless {
        fn buffer(&self) -> (&str, Option<&Path>) {
            (&self.doc.text, self.doc.path.as_deref())
        }

        fn typing(&self) -> Option<(usize, usize)> {
            self.insert
        }

        fn agent_edit(&mut self, text: String, label: String) {
            let before = Snapshot {
                text: self.doc.text.clone(),
                cursor: self.cursor,
            };
            self.history.record(before, Some(label));
            self.cursor = crate::reload::map_offset(&self.doc.text, &text, self.cursor);
            if let Some((a, b)) = self.insert {
                self.insert = Some((
                    crate::reload::map_offset(&self.doc.text, &text, a),
                    crate::reload::map_offset(&self.doc.text, &text, b),
                ));
            }
            self.doc.text = text;
            self.doc.changed();
        }

        fn view(&self) -> Value {
            json!({
                "mode": if self.insert.is_some() { "insert" } else { "normal" },
                "selection": {"nodes": self.selection},
                "dirty": self.doc.dirty(),
            })
        }

        fn control(&mut self, req: &Request) -> Reply {
            let g = isoline_edit::graph::build(&self.doc.text, &self.doc.compiled);
            let names = |list: Vec<String>| -> Result<Vec<String>, Error> {
                for n in &list {
                    isoline_cli::cmd::graph::model::find(&g, n).map_err(Error::not_found)?;
                }
                Ok(list)
            };
            match req.cmd.as_str() {
                "select" => {
                    self.selection = names(req.strs("nodes"))?;
                    Ok(json!({"selection": self.selection}))
                }
                "focus" => {
                    let n = names(req.strs("node"))?;
                    self.selection = n.clone();
                    self.framed = n;
                    Ok(json!({}))
                }
                "mode" => {
                    match req.str("mode") {
                        Some("insert") => self.insert = Some((self.cursor, self.cursor)),
                        Some("normal") => self.insert = None,
                        _ => return Err(Error::usage("mode is normal or insert")),
                    }
                    Ok(json!({}))
                }
                "save" => {
                    let p = self
                        .doc
                        .save()
                        .map_err(|e| Error::new("no_file", e.to_string()))?;
                    Ok(json!({"file": p.to_string_lossy(), "saved": true}))
                }
                _ => Err(Error::new("unsupported", "not in the headless editor")),
            }
        }

        fn snapshot(&mut self, _: &Request, _: PathBuf, _: &Sender<Reply>) -> Option<Reply> {
            Some(Err(Error::new("unsupported", "no screen")))
        }

        fn toast(&mut self, text: &str) {
            self.toasts.push(text.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    //! The protocol against a headless editor core (#104): requests go
    //! through [`Core`] (token, version, permission) and [`Agent`] (the
    //! commands) to a [`headless::Headless`] editor, as the UI thread runs
    //! them, with no window and no transport.

    use super::headless::Headless;
    use super::*;

    const SRC: &str =
        "#[pos(0, 0)]\nparam k = 2\n#[pos(280, 0)]\nlet a = k * 2\n#[pos(560, 0)]\nout a = a\n";

    /// An agent and a core whose handler runs requests on `host` inline.
    struct Rig {
        agent: Agent,
        host: Headless,
        token: String,
        core: Core,
    }

    impl Rig {
        fn new(src: &str) -> Rig {
            let agent = Agent::default();
            let token = isoline_session::new_token();
            // The handler is never called: `ask` runs the editor side
            // itself, as `App` does on its UI thread.
            let core = Core::new(
                token.clone(),
                json!({}),
                agent.events.clone(),
                Arc::new(|r: Request| Ok(json!({"forward": r.actor}))),
            );
            let mut r = Rig {
                agent,
                host: Headless::new(src),
                token,
                core,
            };
            r.frame();
            r
        }

        /// One frame: what the app does after handling input.
        fn frame(&mut self) {
            let o = self.host.observed();
            self.agent.observe(o);
        }

        /// Send `cmd` through the core, then (if it was forwarded) run it
        /// on the editor side; the JSON response.
        fn ask(&mut self, cmd: &str, args: Value) -> Value {
            self.ask_as(None, cmd, args)
        }

        /// [`Rig::ask`] with `"as": actor`.
        fn ask_as(&mut self, actor: Option<&str>, cmd: &str, args: Value) -> Value {
            let mut line = json!({"v": 1, "token": self.token, "cmd": cmd, "args": args});
            if let Some(a) = actor {
                line["as"] = json!(a);
            }
            let first: Value = serde_json::from_str(&self.core.handle(&line.to_string())).unwrap();
            if first.get("forward").is_none() {
                return first;
            }
            assert_eq!(first["forward"], json!(actor), "the core passes \"as\" on");
            let (tx, _rx) = std::sync::mpsc::channel();
            let req = Request::new(cmd, args).by(actor);
            let reply = self
                .agent
                .handle(&mut self.host, &req, &tx)
                .expect("an answer now");
            self.frame();
            serde_json::from_str(&isoline_session::response(&reply)).unwrap()
        }
    }

    #[test]
    fn state_select_and_events() {
        let mut r = Rig::new(SRC);
        let s = r.ask("state", json!({}));
        assert_eq!(s["ok"], true, "{s}");
        assert_eq!(s["mode"], "normal");
        assert_eq!(s["revision"], 0);
        assert_eq!(s["permission"], "edit");
        assert!(s["file"].as_str().unwrap().ends_with("g.isoline"));
        let c0 = s["counter"].as_u64().unwrap();

        let r1 = r.ask("select", json!({"nodes": ["a", "k"]}));
        assert_eq!(r1["ok"], true, "{r1}");
        let bad = r.ask("select", json!({"nodes": ["nope"]}));
        assert_eq!(bad["error"]["code"], "not_found", "{bad}");

        let ev = r.ask("events", json!({"since": c0}));
        let kinds: Vec<&str> = ev["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["kind"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["selection"], "{ev}");
        assert_eq!(ev["events"][0]["nodes"], json!(["a", "k"]));
    }

    #[test]
    fn a_live_edit_is_one_labelled_undo_step() {
        let mut r = Rig::new(SRC);
        let c0 = r.ask("hello", json!({}))["counter"].as_u64().unwrap();
        let e = r.ask(
            "edit",
            json!({"edits": [{"op": "rename", "node": "a", "to": "bump"}]}),
        );
        assert_eq!(e["ok"], true, "{e}");
        assert_eq!(e["label"], "external: renamed a → bump");
        assert!(
            r.host.doc.text.contains("let bump = k * 2"),
            "{}",
            r.host.doc.text
        );
        assert!(r.host.doc.dirty());
        let s = r.ask("state", json!({}));
        assert_eq!(s["revision"], 1);
        let ev = r.ask("events", json!({"since": c0}));
        let edit = ev["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["kind"] == "edit")
            .unwrap()
            .clone();
        assert_eq!(edit["actor"], "external", "{ev}");
        assert_eq!(edit["label"], "external: renamed a → bump");
        // Undo takes back exactly that step, with its label.
        assert_eq!(r.host.undo().as_deref(), Some("external: renamed a → bump"));
        assert_eq!(r.host.doc.text, SRC);
        r.frame();
        let ev = r.ask("events", json!({"since": edit["id"]}));
        assert_eq!(ev["events"][0]["actor"], "user", "{ev}");
    }

    #[test]
    fn a_live_edit_is_validated_like_the_cli() {
        let mut r = Rig::new(SRC);
        // An unknown node: refused, nothing changes.
        let e = r.ask("edit", json!({"edits": [{"op": "rm", "nodes": ["zz"]}]}));
        assert_eq!(e["error"]["code"], "not_found", "{e}");
        assert_eq!(r.host.doc.text, SRC);
        // A result that would not compile: refused with its diagnostics.
        let e = r.ask(
            "edit",
            json!({"edits": [{"op": "rename", "node": "a", "to": "k"}]}),
        );
        assert_eq!(e["error"]["code"], "refused", "{e}");
        assert_eq!(r.host.doc.text, SRC);
        assert!(!r.host.history.can_undo());
        // A bad request.
        let e = r.ask("edit", json!({"edits": [{"op": "fly"}]}));
        assert_eq!(e["error"]["code"], "usage", "{e}");
        // A stale revision.
        let e = r.ask(
            "edit",
            json!({"revision": 7, "edits": [{"op": "mv", "node": "a", "at": [300, 40]}]}),
        );
        assert_eq!(e["error"]["code"], "stale", "{e}");
        let e = r.ask(
            "edit",
            json!({"revision": 0, "edits": [{"op": "mv", "node": "a", "at": [300, 40]}]}),
        );
        assert_eq!(e["ok"], true, "{e}");
    }

    #[test]
    fn an_edit_overlapping_the_users_insert_selection_is_refused() {
        let mut r = Rig::new(SRC);
        // The user is typing on `let a = k * 2`.
        let at = SRC.find("k * 2").unwrap();
        r.host.insert = Some((at, at + 5));
        let e = r.ask(
            "edit",
            json!({"edits": [{"op": "rename", "node": "k", "to": "kk"}]}),
        );
        assert_eq!(e["error"]["code"], "conflict", "{e}");
        assert_eq!(e["error"]["lines"], json!([4, 4]));
        assert_eq!(r.host.doc.text, SRC);
        // Moving `a` rewrites its `#[pos]` line, just above: allowed, and
        // the user's selection stays on the same text.
        let e = r.ask(
            "edit",
            json!({"edits": [{"op": "mv", "node": "a", "at": [300, 40]}]}),
        );
        assert_eq!(e["ok"], true, "{e}");
        let (a, b) = r.host.insert.unwrap();
        assert_eq!(&r.host.doc.text[a..b], "k * 2");
        // Adding a node elsewhere: allowed too.
        let e = r.ask("edit", json!({"edits": [{"op": "add", "entry": "fbm"}]}));
        assert_eq!(e["ok"], true, "{e}");
        let (a, b) = r.host.insert.unwrap();
        assert_eq!(&r.host.doc.text[a..b], "k * 2");
        // Back in NORMAL, the rename goes through.
        r.host.insert = None;
        let e = r.ask(
            "edit",
            json!({"edits": [{"op": "rename", "node": "k", "to": "kk"}]}),
        );
        assert_eq!(e["ok"], true, "{e}");
    }

    #[test]
    fn read_only_refuses_edits_and_control_but_answers_queries() {
        let mut r = Rig::new(SRC);
        r.core.set_permission(Permission::ReadOnly);
        r.agent.perm = Permission::ReadOnly;
        for (cmd, args) in [
            ("edit", json!({"edits": [{"op": "rm", "nodes": ["a"]}]})),
            ("select", json!({"nodes": ["a"]})),
            ("mark", json!({"nodes": ["a"]})),
            ("toast", json!({"text": "hi"})),
            ("mode", json!({"mode": "insert"})),
            ("save", json!({})),
        ] {
            let e = r.ask(cmd, args);
            assert_eq!(e["error"]["code"], "permission", "{cmd}: {e}");
        }
        assert_eq!(r.host.doc.text, SRC);
        assert!(r.host.toasts.is_empty());
        assert_eq!(r.ask("state", json!({}))["permission"], "read-only");
        assert_eq!(r.ask("text", json!({}))["text"], SRC);
        assert_eq!(r.ask("events", json!({"since": 0}))["ok"], true);
    }

    #[test]
    fn set_code_then_save() {
        let mut r = Rig::new(SRC);
        let e = r.ask(
            "edit",
            json!({"edits": [{"op": "set-code", "node": "a", "code": "k * 3 + 1"}]}),
        );
        assert_eq!(e["ok"], true, "{e}");
        assert!(
            r.host.doc.text.contains("let a = k * 3 + 1"),
            "{}",
            r.host.doc.text
        );
        let path = r.host.doc.path.clone().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), SRC);
        let s = r.ask("save", json!({}));
        assert_eq!(s["ok"], true, "{s}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), r.host.doc.text);
        assert!(!r.host.doc.dirty());
    }

    #[test]
    fn marks_and_toasts() {
        let mut r = Rig::new(SRC);
        let m = r.ask("mark", json!({"nodes": ["a"], "label": "look"}));
        assert_eq!(m["mark"]["id"], 1, "{m}");
        let m2 = r.ask(
            "mark",
            json!({"code": {"from": [2, 1], "to": [2, 6]}, "label": "here", "ttl": 0.05}),
        );
        assert_eq!(m2["mark"]["id"], 2, "{m2}");
        assert_eq!(m2["mark"]["actor"], "external", "{m2}");
        assert_eq!(r.agent.marks[1].caption(), "external: here");
        assert_eq!(
            r.ask("state", json!({}))["marks"].as_array().unwrap().len(),
            2
        );
        std::thread::sleep(Duration::from_millis(80));
        let s = r.ask("state", json!({}));
        assert_eq!(s["marks"].as_array().unwrap().len(), 1, "the ttl ran out");
        assert_eq!(
            r.ask("unmark", json!({"id": 9}))["error"]["code"],
            "not_found"
        );
        assert_eq!(r.ask("unmark", json!({"id": 1}))["removed"], 1);
        assert_eq!(
            r.ask("mark", json!({"label": "x"}))["error"]["code"],
            "usage"
        );
        r.ask("toast", json!({"text": "done"}));
        assert_eq!(r.host.toasts, ["external: done"]);
    }

    #[test]
    fn as_names_the_caller_everywhere_it_shows() {
        let mut r = Rig::new(SRC);
        let c0 = r.agent.events.counter();
        // The undo label, the edit's answer and its event.
        let e = r.ask_as(
            Some("claude"),
            "edit",
            json!({"edits": [{"op": "rename", "node": "a", "to": "bump"}]}),
        );
        assert_eq!(e["label"], "claude: renamed a → bump", "{e}");
        // The mark, its answer, its caption and its event.
        let m = r.ask_as(Some("ci"), "mark", json!({"nodes": ["k"], "label": "look"}));
        assert_eq!(m["mark"]["actor"], "ci", "{m}");
        assert_eq!(r.agent.marks[0].caption(), "ci: look");
        let m = r.ask_as(Some("watcher"), "mark", json!({"nodes": ["k"]}));
        assert_eq!(m["mark"]["actor"], "watcher", "{m}");
        assert_eq!(r.agent.marks[1].caption(), "watcher", "no label: the name");
        // The toast and its event.
        r.ask_as(Some("claude"), "toast", json!({"text": "done"}));
        assert_eq!(r.host.toasts, ["claude: done"]);
        let ev = r.ask("events", json!({"since": c0}));
        let by: Vec<(String, String)> = ev["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                (
                    e["kind"].as_str().unwrap().to_string(),
                    e["actor"].as_str().unwrap_or("-").to_string(),
                )
            })
            .collect();
        let want: Vec<(String, String)> = [
            ("edit", "claude"),
            ("mark", "ci"),
            ("mark", "watcher"),
            ("toast", "claude"),
        ]
        .iter()
        .map(|(k, a)| (k.to_string(), a.to_string()))
        .collect();
        assert_eq!(by, want, "{ev}");
        assert_eq!(ev["events"][0]["label"], "claude: renamed a → bump");
        assert_eq!(ev["events"][3]["text"], "done");
        assert_eq!(r.host.undo().as_deref(), Some("claude: renamed a → bump"));
        // A bad name: refused before it reaches the editor, nothing changes.
        for bad in ["", "two\nlines", "user", &"x".repeat(33)] {
            let e = r.ask_as(Some(bad), "toast", json!({"text": "hi"}));
            assert_eq!(e["error"]["code"], "usage", "{bad:?}: {e}");
        }
        assert_eq!(r.host.toasts.len(), 1);
    }

    #[test]
    fn a_reload_is_not_a_user_edit() {
        let mut r = Rig::new(SRC);
        let c0 = r.agent.events.counter();
        let new = SRC.replace("k * 2", "k * 3");
        r.agent.expect_reload(&new);
        r.host.doc.text = new;
        r.frame();
        let (ev, _) = r.agent.events.since(c0, Duration::ZERO);
        assert!(ev.iter().all(|e| e.kind != "edit"), "{ev:?}");
        assert_eq!(r.agent.revision, 1);
    }
}
