//! The live session of the isoline editor (#104, #122, docs/reference/session-protocol.md):
//! how an external program (a script, an agent, a file watcher, a
//! test harness, …) drives the open editor.
//!
//! Each running `isoline-editor` listens on a **local** endpoint (a named
//! pipe on Windows, a Unix socket elsewhere; never the network) and writes a
//! session file with its pid, open file, endpoint and a random token into a
//! per-user directory ([`dir`]). `isoline session …` and `isoline graph …
//! --live` find it there and send one JSON request per connection
//! ([`client`]); every request carries the token.
//!
//! The protocol itself ([`Core::handle`]) is transport-free: a request line
//! in, a response line out. It checks the version, the token and the
//! permission, answers `hello` and `events` itself (so a long poll never
//! waits on the editor's frame), and hands every other command to the
//! editor's [`Handler`].

pub mod client;
pub mod dir;
pub mod events;
pub mod server;

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

pub use events::{Event, EventLog};

/// The protocol version: `"v"` of every request and response. A request for
/// another version is refused with `"code": "version"`.
///
/// It changes only when a change would break a client or an editor of the
/// same version. New **optional** request fields (`"as"`, #122) keep it:
/// an editor that predates a field ignores it, and a request without one
/// means what it always did.
pub const PROTOCOL: u64 = 1;

/// Who a request is from when it gives no `"as"`: undo labels, marks,
/// toasts and events say `external`.
pub const DEFAULT_ACTOR: &str = "external";

/// The longest `"as"` name, in characters.
pub const MAX_ACTOR: usize = 32;

/// Check an `"as"` name (`--as NAME`): 1 to [`MAX_ACTOR`] printable
/// characters, not all spaces, with no control characters (newlines, tabs,
/// …) and no invisible formatting ones (zero-width, bidi overrides); and not
/// `user`, which is the person at the editor.
pub fn check_actor(name: &str) -> Result<(), String> {
    let n = name.chars().count();
    if name.trim().is_empty() {
        return Err(format!(
            "the name is empty; give 1 to {MAX_ACTOR} printable characters"
        ));
    }
    if n > MAX_ACTOR {
        return Err(format!(
            "the name is {n} characters long; at most {MAX_ACTOR}"
        ));
    }
    if let Some(c) = name.chars().find(|c| c.is_control() || invisible(*c)) {
        return Err(format!(
            "the name has the unprintable character U+{:04X}; use printable characters only (no newlines)",
            c as u32
        ));
    }
    if name.trim() == "user" {
        return Err("`user` is the person at the editor; pick another name".into());
    }
    Ok(())
}

/// Make an `"as"` name out of any string (an MCP client's name, #123):
/// control and invisible characters become spaces, runs of spaces one
/// space, the ends are trimmed and the rest cut to [`MAX_ACTOR`]
/// characters. `None` when nothing that [`check_actor`] accepts is left
/// (an empty name, `user`): the request then goes as [`DEFAULT_ACTOR`].
pub fn sanitize_actor(name: &str) -> Option<String> {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || invisible(c) {
                ' '
            } else {
                c
            }
        })
        .collect();
    let joined = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut: String = joined.chars().take(MAX_ACTOR).collect();
    let cut = cut.trim_end().to_string();
    check_actor(&cut).is_ok().then_some(cut)
}

/// Characters that print as nothing or reorder the text around them.
fn invisible(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{061C}' | '\u{180E}' | '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}' | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}')
}

/// The longest `events --wait`.
pub const MAX_WAIT: Duration = Duration::from_secs(60);

/// What the user lets external programs do, from the status bar (#104). Saved per
/// user by the editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Permission {
    /// Everything: queries, control, marks and live edits.
    #[default]
    Edit,
    /// Queries only: `state`, `events`, `text`, `snapshot`.
    ReadOnly,
    /// No endpoint at all: the editor stops listening and removes its
    /// session file.
    Off,
}

impl Permission {
    pub fn name(self) -> &'static str {
        match self {
            Permission::Edit => "edit",
            Permission::ReadOnly => "read-only",
            Permission::Off => "off",
        }
    }

    pub fn parse(s: &str) -> Option<Permission> {
        Some(match s {
            "edit" => Permission::Edit,
            "read-only" => Permission::ReadOnly,
            "off" => Permission::Off,
            _ => return None,
        })
    }

    /// The next one of the status bar's toggle.
    pub fn next(self) -> Permission {
        match self {
            Permission::Edit => Permission::ReadOnly,
            Permission::ReadOnly => Permission::Off,
            Permission::Off => Permission::Edit,
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Permission::Edit => 0,
            Permission::ReadOnly => 1,
            Permission::Off => 2,
        }
    }

    fn from_u8(v: u8) -> Permission {
        match v {
            0 => Permission::Edit,
            1 => Permission::ReadOnly,
            _ => Permission::Off,
        }
    }
}

/// What a command may do, for the permission check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// Looks only: allowed read-only.
    Read,
    /// Drives the editor's view or points things out.
    Control,
    /// Changes the buffer.
    Edit,
}

/// The commands, with their class. The editor's [`Handler`] gets every one
/// but `hello` and `events`.
pub const COMMANDS: &[(&str, Class)] = &[
    ("hello", Class::Read),
    ("state", Class::Read),
    ("events", Class::Read),
    ("text", Class::Read),
    ("snapshot", Class::Read),
    ("select", Class::Control),
    ("focus", Class::Control),
    ("frame", Class::Control),
    ("open", Class::Control),
    ("preview", Class::Control),
    ("cursor", Class::Control),
    ("mode", Class::Control),
    ("mark", Class::Control),
    ("unmark", Class::Control),
    ("toast", Class::Control),
    ("gpu-reset", Class::Control),
    ("edit", Class::Edit),
    ("save", Class::Edit),
];

pub fn class(cmd: &str) -> Option<Class> {
    COMMANDS.iter().find(|(c, _)| *c == cmd).map(|(_, k)| *k)
}

/// Whether `perm` allows a command of class `k`.
pub fn allows(perm: Permission, k: Class) -> bool {
    match perm {
        Permission::Edit => true,
        Permission::ReadOnly => k == Class::Read,
        Permission::Off => false,
    }
}

/// A request: `{"v": 1, "token": "…", "cmd": "state", "args": {…}}`, and
/// optionally `"as": "NAME"`, who it is from (#122).
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub cmd: String,
    pub args: Value,
    /// The `"as"` name, checked by [`check_actor`]; `None` for the default.
    pub actor: Option<String>,
}

impl Request {
    pub fn new(cmd: &str, args: Value) -> Request {
        Request {
            cmd: cmd.to_string(),
            args,
            actor: None,
        }
    }

    /// The request, from `actor` (`None`: the default).
    pub fn by(mut self, actor: Option<&str>) -> Request {
        self.actor = actor.map(str::to_string);
        self
    }

    /// Who it is from: its `"as"`, else [`DEFAULT_ACTOR`].
    pub fn actor(&self) -> &str {
        self.actor.as_deref().unwrap_or(DEFAULT_ACTOR)
    }

    /// The request as one line of JSON, with `token`; `"as"` only when set,
    /// so a request without a name is the line it was before #122.
    pub fn line(&self, token: &str) -> String {
        let mut v = json!({"v": PROTOCOL, "token": token, "cmd": self.cmd, "args": self.args});
        if let Some(a) = &self.actor {
            v["as"] = json!(a);
        }
        v.to_string()
    }

    /// A string argument.
    pub fn str(&self, k: &str) -> Option<&str> {
        self.args.get(k).and_then(Value::as_str)
    }

    /// A list of strings (or one string) argument.
    pub fn strs(&self, k: &str) -> Vec<String> {
        match self.args.get(k) {
            Some(Value::String(s)) => vec![s.clone()],
            Some(Value::Array(a)) => a
                .iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect(),
            _ => Vec::new(),
        }
    }
}

/// Why a request failed: `{"ok": false, "error": {"code", "message"}}`.
#[derive(Clone, Debug, PartialEq)]
pub struct Error {
    pub code: &'static str,
    pub message: String,
    /// More fields for the error object (an edit's diagnostics).
    pub extra: Option<Value>,
}

impl Error {
    pub fn new(code: &'static str, message: impl Into<String>) -> Error {
        Error {
            code,
            message: message.into(),
            extra: None,
        }
    }

    pub fn with(mut self, extra: Value) -> Error {
        self.extra = Some(extra);
        self
    }

    /// A bad or missing argument.
    pub fn usage(message: impl Into<String>) -> Error {
        Error::new("usage", message)
    }

    /// No such node, output or mark.
    pub fn not_found(message: impl Into<String>) -> Error {
        Error::new("not_found", message)
    }
}

/// A command's answer: the fields of a successful response, or an error.
pub type Reply = Result<Value, Error>;

/// The response line for `reply`.
pub fn response(reply: &Reply) -> String {
    match reply {
        Ok(v) => {
            let mut out = json!({"v": PROTOCOL, "ok": true});
            if let Value::Object(o) = v {
                for (k, x) in o {
                    out[k] = x.clone();
                }
            }
            out.to_string()
        }
        Err(e) => {
            let mut err = json!({"code": e.code, "message": e.message});
            if let Some(Value::Object(o)) = &e.extra {
                for (k, x) in o {
                    err[k] = x.clone();
                }
            }
            json!({"v": PROTOCOL, "ok": false, "error": err}).to_string()
        }
    }
}

/// The editor's side: runs a command (never `hello` or `events`) and
/// answers. Called on a server thread; the editor forwards it to its UI
/// thread.
pub type Handler = Arc<dyn Fn(Request) -> Reply + Send + Sync>;

/// The protocol, without a transport: [`Core::handle`] turns a request line
/// into a response line.
#[derive(Clone)]
pub struct Core {
    token: String,
    perm: Arc<AtomicU8>,
    pub events: Arc<EventLog>,
    /// `hello`'s fields: pid, file, editor version.
    pub info: Value,
    handler: Handler,
}

impl Core {
    pub fn new(token: String, info: Value, events: Arc<EventLog>, handler: Handler) -> Core {
        Core {
            token,
            perm: Arc::new(AtomicU8::new(Permission::Edit.to_u8())),
            events,
            info,
            handler,
        }
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn permission(&self) -> Permission {
        Permission::from_u8(self.perm.load(Ordering::SeqCst))
    }

    pub fn set_permission(&self, p: Permission) {
        self.perm.store(p.to_u8(), Ordering::SeqCst);
    }

    /// Answer one request line.
    pub fn handle(&self, line: &str) -> String {
        response(&self.reply(line))
    }

    fn reply(&self, line: &str) -> Reply {
        let v: Value = serde_json::from_str(line.trim())
            .map_err(|e| Error::new("bad_request", format!("not JSON: {e}")))?;
        let version = v.get("v").and_then(Value::as_u64);
        if version != Some(PROTOCOL) {
            return Err(Error::new(
                "version",
                format!(
                    "this editor speaks protocol {PROTOCOL}, the request is {}",
                    version.map_or("unversioned".to_string(), |n| n.to_string())
                ),
            ));
        }
        let token = v.get("token").and_then(Value::as_str).unwrap_or("");
        if !same(token.as_bytes(), self.token.as_bytes()) {
            return Err(Error::new("token", "wrong or missing token"));
        }
        let cmd = v
            .get("cmd")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::new("bad_request", "the request has no \"cmd\""))?;
        let actor = match v.get("as") {
            None | Some(Value::Null) => None,
            Some(Value::String(a)) => {
                check_actor(a).map_err(|m| Error::usage(format!("\"as\": {m}")))?;
                Some(a.as_str())
            }
            Some(_) => return Err(Error::usage("\"as\": the name is a string")),
        };
        let req = Request::new(cmd, v.get("args").cloned().unwrap_or(json!({}))).by(actor);
        let k = class(cmd)
            .ok_or_else(|| Error::new("unknown_command", format!("unknown command `{cmd}`")))?;
        let perm = self.permission();
        if !allows(perm, k) {
            return Err(Error::new(
                "permission",
                match perm {
                    Permission::ReadOnly => format!(
                        "the editor is read-only for external programs: `{cmd}` is refused (the user can allow edits in the status bar)"
                    ),
                    _ => "the editor has switched external access off".to_string(),
                },
            ));
        }
        match cmd {
            "hello" => {
                let mut out = self.info.clone();
                out["protocol"] = json!(PROTOCOL);
                out["permission"] = json!(perm.name());
                out["counter"] = json!(self.events.counter());
                Ok(out)
            }
            "events" => {
                let since = req.args.get("since").and_then(Value::as_u64).unwrap_or(0);
                let wait = req
                    .args
                    .get("wait")
                    .and_then(Value::as_f64)
                    .map(|s| Duration::from_secs_f64(s.max(0.0)).min(MAX_WAIT))
                    .unwrap_or_default();
                let (events, counter) = self.events.since(since, wait);
                Ok(json!({
                    "counter": counter,
                    "events": events.iter().map(Event::to_json).collect::<Vec<_>>(),
                }))
            }
            _ => (self.handler)(req),
        }
    }
}

/// Compare two byte strings in time that depends only on their lengths.
fn same(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A fresh random token: 32 hex digits from the OS's generator.
pub fn new_token() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("the OS random generator");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn core(handler: Handler) -> Core {
        Core::new(
            "secret".into(),
            json!({"pid": 1, "file": "a.isoline"}),
            Arc::new(EventLog::default()),
            handler,
        )
    }

    fn echo() -> Handler {
        Arc::new(|r: Request| Ok(json!({"cmd": r.cmd, "args": r.args})))
    }

    fn ask(c: &Core, v: Value) -> Value {
        serde_json::from_str(&c.handle(&v.to_string())).unwrap()
    }

    #[test]
    fn token_and_version_are_checked() {
        let c = core(echo());
        let ok = ask(&c, json!({"v": 1, "token": "secret", "cmd": "state"}));
        assert_eq!(ok["ok"], true, "{ok}");
        assert_eq!(ok["cmd"], "state");
        for bad in [
            json!({"v": 1, "token": "secrex", "cmd": "state"}),
            json!({"v": 1, "token": "secret2", "cmd": "state"}),
            json!({"v": 1, "cmd": "state"}),
        ] {
            let r = ask(&c, bad);
            assert_eq!(r["ok"], false);
            assert_eq!(r["error"]["code"], "token", "{r}");
        }
        let r = ask(&c, json!({"v": 2, "token": "secret", "cmd": "state"}));
        assert_eq!(r["error"]["code"], "version", "{r}");
        assert_eq!(r["v"], 1);
        let r: Value = serde_json::from_str(&c.handle("{not json")).unwrap();
        assert_eq!(r["error"]["code"], "bad_request");
        let r = ask(&c, json!({"v": 1, "token": "secret", "cmd": "dance"}));
        assert_eq!(r["error"]["code"], "unknown_command");
    }

    #[test]
    fn permissions_gate_by_class() {
        let c = core(echo());
        let send = |cmd: &str| ask(&c, json!({"v": 1, "token": "secret", "cmd": cmd}));
        for (cmd, _) in COMMANDS {
            assert_eq!(send(cmd)["ok"], true, "{cmd}");
        }
        c.set_permission(Permission::ReadOnly);
        for (cmd, k) in COMMANDS {
            let r = send(cmd);
            assert_eq!(r["ok"], *k == Class::Read, "{cmd}: {r}");
            if *k != Class::Read {
                assert_eq!(r["error"]["code"], "permission");
            }
        }
        assert_eq!(send("hello")["permission"], "read-only");
        c.set_permission(Permission::Off);
        assert_eq!(send("state")["error"]["code"], "permission");
    }

    #[test]
    fn hello_and_events_never_reach_the_editor() {
        let c = core(Arc::new(|_| panic!("handler called")));
        let r = ask(&c, json!({"v": 1, "token": "secret", "cmd": "hello"}));
        assert_eq!(r["protocol"], 1);
        assert_eq!(r["file"], "a.isoline");
        assert_eq!(r["permission"], "edit");
        c.events
            .push("selection", Some("user"), json!({"nodes": ["a"]}));
        let r = ask(
            &c,
            json!({"v": 1, "token": "secret", "cmd": "events", "args": {"since": 0}}),
        );
        assert_eq!(r["counter"], 1);
        assert_eq!(r["events"][0]["kind"], "selection");
        assert_eq!(r["events"][0]["actor"], "user");
    }

    #[test]
    fn errors_carry_their_extra_fields() {
        let c = core(Arc::new(|_| {
            Err(Error::new("refused", "no").with(json!({"diagnostics": [1]})))
        }));
        let r = ask(&c, json!({"v": 1, "token": "secret", "cmd": "edit"}));
        assert_eq!(r["error"]["code"], "refused");
        assert_eq!(r["error"]["diagnostics"][0], 1);
    }

    #[test]
    fn as_names_the_caller_and_is_checked() {
        let c = core(Arc::new(|r: Request| {
            Ok(json!({"actor": r.actor(), "named": r.actor.is_some()}))
        }));
        // No "as": the default, as before #122.
        let r = ask(&c, json!({"v": 1, "token": "secret", "cmd": "toast"}));
        assert_eq!(r["actor"], "external", "{r}");
        assert_eq!(r["named"], false, "{r}");
        let r = ask(
            &c,
            json!({"v": 1, "token": "secret", "cmd": "toast", "as": null}),
        );
        assert_eq!(r["actor"], "external", "{r}");
        let r = ask(
            &c,
            json!({"v": 1, "token": "secret", "cmd": "toast", "as": "claude"}),
        );
        assert_eq!(r["actor"], "claude", "{r}");
        let r = ask(
            &c,
            json!({"v": 1, "token": "secret", "cmd": "toast", "as": "ünï code"}),
        );
        assert_eq!(r["actor"], "ünï code", "{r}");
        for bad in [
            json!(""),
            json!("   "),
            json!("two\nlines"),
            json!("tab\there"),
            json!("bell\u{7}"),
            json!("rtl\u{202e}"),
            json!("zero\u{200b}width"),
            json!("x".repeat(33)),
            json!("user"),
            json!(7),
        ] {
            let r = ask(
                &c,
                json!({"v": 1, "token": "secret", "cmd": "toast", "as": bad}),
            );
            assert_eq!(r["ok"], false, "{bad}: {r}");
            assert_eq!(r["error"]["code"], "usage", "{bad}: {r}");
            let m = r["error"]["message"].as_str().unwrap();
            assert!(m.starts_with("\"as\": "), "{r}");
        }
        assert!(
            check_actor(&"é".repeat(32)).is_ok(),
            "characters, not bytes"
        );
        assert!(check_actor(&"é".repeat(33)).is_err());
        // Any client name becomes a valid one, or none.
        assert_eq!(
            sanitize_actor("claude-code").as_deref(),
            Some("claude-code")
        );
        assert_eq!(
            sanitize_actor("  my\tagent\u{200B}\n x ").as_deref(),
            Some("my agent x")
        );
        assert_eq!(sanitize_actor(&"a".repeat(40)), Some("a".repeat(32)));
        assert_eq!(
            sanitize_actor(&format!("{} b", "a".repeat(31))).as_deref(),
            Some(&*"a".repeat(31))
        );
        assert_eq!(sanitize_actor(" \u{202E} "), None);
        assert_eq!(sanitize_actor("user"), None);
        // The line carries "as" only when it is set.
        let plain: Value =
            serde_json::from_str(&Request::new("toast", json!({})).line("t")).unwrap();
        assert!(plain.get("as").is_none(), "{plain}");
        let named: Value =
            serde_json::from_str(&Request::new("toast", json!({})).by(Some("ci")).line("t"))
                .unwrap();
        assert_eq!(named["as"], "ci");
    }

    #[test]
    fn tokens_are_random_hex() {
        let (a, b) = (new_token(), new_token());
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }
}
