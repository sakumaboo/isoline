//! `isoline session`: drive the running editor from outside, alongside its
//! user (#104, #122, docs/reference/session-protocol.md), for any external program (a
//! script, an agent, …). Each command finds an editor through its session
//! file, sends one request over the editor's local endpoint and prints the
//! answer: text, or the response object with `--json`. Every command, and
//! `graph … --live` edits, take `--as NAME`: who they are from (#139).
//!
//! `isoline graph … --live` goes through the same client ([`connect`],
//! [`call`]).

use std::path::{Path, PathBuf};

use isoline_session::dir::Session;
use isoline_session::{Request, client};
use serde_json::{Value, json};

use crate::term::{MessageFormat, Term};
use crate::{EXIT_DIAGNOSTICS, EXIT_IO, EXIT_USAGE};

#[derive(clap::Args)]
pub struct SessionArgs {
    #[command(subcommand)]
    pub cmd: SessionCmd,
}

/// Flags of every command that talks to one editor.
#[derive(clap::Args, Clone, Debug, Default)]
pub struct Pick {
    /// The editor: its pid, or the file it has open (default: the only one,
    /// else the one with the file of the last --live edit)
    #[arg(long, value_name = "PID|FILE")]
    pub session: Option<String>,
    /// Print the editor's response as one JSON object
    #[arg(long)]
    pub json: bool,
    /// Who the request is from, in the editor's events, marks and toasts
    /// (1-32 printable characters; default: external)
    #[arg(long = "as", value_name = "NAME")]
    pub as_: Option<String>,
}

#[derive(clap::Subcommand)]
pub enum SessionCmd {
    /// The running editors: pid, file, dirty flag, what external programs
    /// may do
    Ls {
        #[arg(long)]
        json: bool,
    },
    /// What the user sees: file, mode, focus, selection, cursor, view,
    /// preview, diagnostics, the last preview bake (where its time went,
    /// the GPU and its health), and the change counter
    State {
        #[command(flatten)]
        pick: Pick,
    },
    /// The events after change counter N (selection, edit, mode, focus,
    /// saved, reloaded, …); --wait long-polls for the next one
    Events {
        /// Events after this counter (`state` and every answer give it)
        #[arg(long, default_value_t = 0)]
        since: u64,
        /// Wait up to SECS for an event when there is none yet (max 60; over
        /// MCP, 30)
        #[arg(long, value_name = "SECS")]
        wait: Option<f64>,
        #[command(flatten)]
        pick: Pick,
    },
    /// Select nodes on the canvas
    Select {
        /// The nodes: NAME, KIND:NAME (`out:height`) or uv@CONSUMER
        #[arg(required = true)]
        names: Vec<String>,
        #[command(flatten)]
        pick: Pick,
    },
    /// Select a node and frame it
    Focus {
        /// The node: NAME, KIND:NAME (`out:height`) or uv@CONSUMER
        name: String,
        #[command(flatten)]
        pick: Pick,
    },
    /// Frame every node, or the selection
    Frame {
        /// What to frame: every node, or the selected ones
        #[arg(value_enum, default_value_t = FrameWhat::All)]
        what: FrameWhat,
        #[command(flatten)]
        pick: Pick,
    },
    /// Open a node's code editor
    Open {
        /// The node whose code to open
        name: String,
        #[command(flatten)]
        pick: Pick,
    },
    /// Show an output in the preview pane
    Preview {
        /// The output's name (an `out` of the graph)
        output: String,
        #[command(flatten)]
        pick: Pick,
    },
    /// Move the code cursor to LINE[:COL] (1-based)
    Cursor {
        /// Where: LINE or LINE:COL, 1-based (`12`, `12:5`)
        #[arg(value_name = "LINE[:COL]")]
        at: String,
        #[command(flatten)]
        pick: Pick,
    },
    /// Switch the editor to NORMAL or INSERT
    Mode {
        /// The mode to switch to
        #[arg(value_enum)]
        mode: ModeArg,
        #[command(flatten)]
        pick: Pick,
    },
    /// Point something out: outline nodes, or underline code
    /// (`--code L1:C1-L2:C2`), in the session colour with `NAME: label`
    Mark {
        /// The nodes to outline (or give --code instead)
        names: Vec<String>,
        /// A code range instead of nodes: L1:C1-L2:C2 (1-based, end exclusive)
        #[arg(long, value_name = "L1:C1-L2:C2")]
        code: Option<String>,
        /// The text shown with the mark, after `NAME: `
        #[arg(long, default_value = "")]
        label: String,
        /// Remove the mark after SECS
        #[arg(long, value_name = "SECS")]
        ttl: Option<f64>,
        #[command(flatten)]
        pick: Pick,
    },
    /// Remove a mark by id, or all of them
    Unmark {
        /// The mark's id (as `mark` returned it), or `all`
        #[arg(default_value = "all")]
        id: String,
        #[command(flatten)]
        pick: Pick,
    },
    /// Reset the preview's GPU: drop its device and pipelines and re-bake on
    /// a new one (bakes turned slow, or the device was lost)
    GpuReset {
        #[command(flatten)]
        pick: Pick,
    },
    /// Show a short message in the editor, as `NAME: text`
    Toast {
        /// The message
        text: String,
        #[command(flatten)]
        pick: Pick,
    },
    /// Save the editor's buffer to its file, as the user's save does
    /// (formatted when it parses). Refused when external access is
    /// read-only or off, when the buffer has no file, or when the file
    /// changed on disk
    Save {
        #[command(flatten)]
        pick: Pick,
    },
    /// Save a PNG of the preview, the canvas pane, or a node's thumbnail.
    /// It first waits (up to --wait) for the preview bake of the latest
    /// edit; the answer's `stale` says whether the image is older than the
    /// buffer
    Snapshot {
        /// What to capture: the preview pane, the canvas pane, or one
        /// node's thumbnail (give its NAME)
        #[arg(value_enum)]
        what: SnapWhat,
        /// The node, for `node`
        name: Option<String>,
        /// Where to write it (default: a temp file, printed)
        #[arg(long)]
        out: Option<PathBuf>,
        /// Wait up to SECS for the bake of the latest edit (0: take what is
        /// shown now; max 60)
        #[arg(long, value_name = "SECS", default_value_t = DEFAULT_SNAPSHOT_WAIT)]
        wait: f64,
        #[command(flatten)]
        pick: Pick,
    },
}

/// How long `snapshot` waits for the bake of the latest edit by default, in
/// seconds: long enough for a slow shader compile, short of MCP clients'
/// request timeouts.
pub const DEFAULT_SNAPSHOT_WAIT: f64 = 30.0;

#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameWhat {
    All,
    Selection,
}

#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeArg {
    Normal,
    Insert,
}

#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapWhat {
    Preview,
    Canvas,
    Node,
}

/// A failed command: the message, the exit code and (for `--json`) the
/// response or an error object.
pub struct Failed {
    pub message: String,
    pub code: u8,
    pub response: Value,
}

impl Failed {
    fn local(message: String, code: u8, kind: &str) -> Failed {
        Failed {
            response: json!({
                "v": isoline_session::PROTOCOL, "ok": false,
                "error": {"code": kind, "message": message},
            }),
            message,
            code,
        }
    }

    /// Print it (on stdout as JSON with `json`, else on stderr) and give
    /// its exit code.
    pub fn report(&self, json: bool) -> u8 {
        if json {
            outln!("{}", self.response);
        } else {
            Term::new(MessageFormat::Human).verb("error", &self.message);
        }
        self.code
    }
}

/// The editor `spec` names (a pid or a file); with none, the one that has
/// `file` open, else the only one running, else the one that has the file
/// of the last `--live` edit open (#142).
pub fn connect(spec: Option<&str>, file: Option<&Path>) -> Result<Session, Failed> {
    let d = isoline_session::dir::dir().map_err(|e| Failed::local(e, EXIT_IO, "no_session"))?;
    let all = client::live(&d);
    let file_spec = file.map(|f| f.to_string_lossy().into_owned());
    let spec = spec.or(file_spec.as_deref());
    let last = isoline_session::dir::last_live(&d);
    isoline_session::dir::pick(&all, spec, last.as_ref())
        .cloned()
        .map_err(|e| {
            // None matched: say so, or that one runs with access off.
            if e.starts_with("no running editor") {
                let off = isoline_session::dir::off(&d);
                if !off.is_empty() {
                    let m = isoline_session::dir::none_error(&off, spec);
                    let kind = if m.contains("is off") {
                        "access_off"
                    } else {
                        "no_session"
                    };
                    return Failed::local(m, EXIT_IO, kind);
                }
            }
            Failed::local(e, EXIT_IO, "no_session")
        })
}

/// Send `cmd` to `s`; the response, or why it failed.
pub fn call(s: &Session, cmd: &str, args: Value) -> Result<Value, Failed> {
    call_as(s, None, cmd, args)
}

/// [`call`] from `actor` (`--as`; `None`: the default, and no `"as"`).
pub fn call_as(s: &Session, actor: Option<&str>, cmd: &str, args: Value) -> Result<Value, Failed> {
    let r = client::send(s, &Request::new(cmd, args).by(actor))
        .map_err(|e| Failed::local(e.to_string(), EXIT_IO, "transport"))?;
    if r["ok"] == true {
        return Ok(r);
    }
    let code = r["error"]["code"].as_str().unwrap_or("");
    let message = r["error"]["message"]
        .as_str()
        .unwrap_or("the editor refused")
        .to_string();
    Err(Failed {
        message,
        code: match code {
            "usage" | "not_found" | "unknown_command" | "bad_request" => EXIT_USAGE,
            "token" | "version" | "busy" | "gone" | "transport" => EXIT_IO,
            _ => EXIT_DIAGNOSTICS,
        },
        response: r,
    })
}

pub fn run(args: &SessionArgs) -> u8 {
    use SessionCmd as S;
    match &args.cmd {
        S::Ls { json } => ls(*json),
        S::State { pick } => send(pick, "state", json!({}), state_text),
        S::Events { since, wait, pick } => {
            let mut a = json!({"since": since});
            if let Some(w) = wait {
                a["wait"] = json!(w);
            }
            send(pick, "events", a, events_text)
        }
        S::Select { names, pick } => send(pick, "select", json!({"nodes": names}), |r| {
            format!("selected {}\n", list(&r["selection"]))
        }),
        S::Focus { name, pick } => send(pick, "focus", json!({"node": name}), |_| {
            format!("focused {name}\n")
        }),
        S::Frame { what, pick } => {
            let w = match what {
                FrameWhat::All => "all",
                FrameWhat::Selection => "selection",
            };
            send(pick, "frame", json!({"what": w}), |_| {
                format!("framed {w}\n")
            })
        }
        S::Open { name, pick } => send(pick, "open", json!({"node": name}), |_| {
            format!("opened {name}\n")
        }),
        S::Preview { output, pick } => send(pick, "preview", json!({"output": output}), |r| {
            format!("previewing {}\n", r["output"].as_str().unwrap_or(output))
        }),
        S::Cursor { at, pick } => {
            let (line, col) = match parse_line_col(at) {
                Ok(lc) => lc,
                Err(e) => return Failed::local(e, EXIT_USAGE, "usage").report(pick.json),
            };
            send(pick, "cursor", json!({"line": line, "col": col}), |r| {
                format!("cursor at {}:{}\n", r["cursor"]["line"], r["cursor"]["col"])
            })
        }
        S::Mode { mode, pick } => {
            let m = match mode {
                ModeArg::Normal => "normal",
                ModeArg::Insert => "insert",
            };
            send(pick, "mode", json!({"mode": m}), |_| format!("mode {m}\n"))
        }
        S::Mark {
            names,
            code,
            label,
            ttl,
            pick,
        } => {
            let mut a = json!({"label": label});
            match code {
                Some(c) => match parse_range(c) {
                    Ok((from, to)) => {
                        a["code"] = json!({"from": [from.0, from.1], "to": [to.0, to.1]})
                    }
                    Err(e) => return Failed::local(e, EXIT_USAGE, "usage").report(pick.json),
                },
                None if names.is_empty() => {
                    return Failed::local(
                        "name nodes to mark, or give --code L1:C1-L2:C2".into(),
                        EXIT_USAGE,
                        "usage",
                    )
                    .report(pick.json);
                }
                None => a["nodes"] = json!(names),
            }
            if let Some(t) = ttl {
                a["ttl"] = json!(t);
            }
            send(pick, "mark", a, |r| format!("mark {}\n", r["mark"]["id"]))
        }
        S::Unmark { id, pick } => {
            let a = match id.parse::<u64>() {
                Ok(n) => json!({"id": n}),
                Err(_) => json!({"id": id}),
            };
            send(pick, "unmark", a, |r| format!("removed {}\n", r["removed"]))
        }
        S::GpuReset { pick } => send(pick, "gpu-reset", json!({}), |_| {
            "GPU reset requested: the next preview bake opens a new device (see `isoline session state`)\n".into()
        }),
        S::Toast { text, pick } => send(pick, "toast", json!({"text": text}), |_| String::new()),
        S::Save { pick } => send(pick, "save", json!({}), |r| {
            format!("saved {}\n", r["file"].as_str().unwrap_or(""))
        }),
        S::Snapshot {
            what,
            name,
            out,
            wait,
            pick,
        } => {
            let w = match what {
                SnapWhat::Preview => "preview",
                SnapWhat::Canvas => "canvas",
                SnapWhat::Node => "node",
            };
            let mut a = json!({"what": w});
            if *what == SnapWhat::Node {
                match name {
                    Some(n) => a["node"] = json!(n),
                    None => {
                        return Failed::local(
                            "name the node: `isoline session snapshot node NAME`".into(),
                            EXIT_USAGE,
                            "usage",
                        )
                        .report(pick.json);
                    }
                }
            }
            if let Some(o) = out {
                // The editor runs elsewhere: give it an absolute path.
                a["out"] = json!(
                    std::path::absolute(o)
                        .unwrap_or(o.clone())
                        .to_string_lossy()
                );
            }
            if !wait.is_finite() || *wait < 0.0 {
                return Failed::local(
                    format!("--wait is a number of seconds, 0 or more, got {wait}"),
                    EXIT_USAGE,
                    "usage",
                )
                .report(pick.json);
            }
            a["wait"] = json!(wait.min(isoline_session::MAX_WAIT.as_secs_f64()));
            send(pick, "snapshot", a, snapshot_text)
        }
    }
}

/// Send one command to the editor `pick` names, from its `--as` (checked
/// here first, so a bad name fails the same way with or without an
/// editor); print `text(response)`, or the response with `--json`.
fn send(pick: &Pick, cmd: &str, args: Value, text: impl FnOnce(&Value) -> String) -> u8 {
    let actor = pick.as_.as_deref();
    if let Some(a) = actor
        && let Err(m) = isoline_session::check_actor(a)
    {
        return Failed::local(format!("--as: {m}"), EXIT_USAGE, "usage").report(pick.json);
    }
    let r = connect(pick.session.as_deref(), None).and_then(|s| call_as(&s, actor, cmd, args));
    match r {
        Ok(v) => {
            if pick.json {
                outln!("{v}");
            } else {
                out!("{}", text(&v));
            }
            0
        }
        Err(f) => f.report(pick.json),
    }
}

fn ls(json: bool) -> u8 {
    let d = match isoline_session::dir::dir() {
        Ok(d) => d,
        Err(e) => return Failed::local(e, EXIT_IO, "no_session").report(json),
    };
    let mut rows: Vec<Value> = client::live(&d)
        .iter()
        .map(|s| {
            let hello = call(s, "hello", json!({})).ok();
            let state = call(s, "state", json!({})).ok();
            json!({
                "pid": s.pid,
                "file": s.file.as_ref().map(|f| f.to_string_lossy().into_owned()),
                "dirty": state.as_ref().and_then(|v| v.get("dirty")).cloned(),
                "permission": hello.as_ref().and_then(|v| v.get("permission")).cloned(),
                "protocol": s.protocol,
            })
        })
        .collect();
    // Editors with external access off: listed, though nothing reaches them.
    for (pid, file) in isoline_session::dir::off(&d) {
        rows.push(json!({
            "pid": pid,
            "file": file.map(|f| f.to_string_lossy().into_owned()),
            "dirty": null,
            "permission": "off",
            "protocol": null,
        }));
    }
    rows.sort_by_key(|r| r["pid"].as_u64());
    if json {
        outln!(
            "{}",
            json!({"v": isoline_session::PROTOCOL, "ok": true, "sessions": rows})
        );
    } else if rows.is_empty() {
        outln!("no running editor");
    } else {
        for r in &rows {
            outln!(
                "{:>7}  {}{}  {}",
                r["pid"],
                r["file"].as_str().unwrap_or("(untitled)"),
                if r["dirty"] == true { " [+]" } else { "" },
                r["permission"].as_str().unwrap_or("?"),
            );
        }
    }
    0
}

fn list(v: &Value) -> String {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

fn state_text(v: &Value) -> String {
    let mut s = format!(
        "{}{}  rev {}  counter {}  external: {}\n",
        v["file"].as_str().unwrap_or("(untitled)"),
        if v["dirty"] == true { " [+]" } else { "" },
        v["revision"],
        v["counter"],
        v["permission"].as_str().unwrap_or("?"),
    );
    s += &format!(
        "mode {}  focus {}\n",
        v["mode"].as_str().unwrap_or("?"),
        v["focus"].as_str().unwrap_or("?")
    );
    s += &format!("selection: {}\n", list(&v["selection"]["nodes"]));
    if let Some(h) = v["hover"]["node"].as_str() {
        s += &format!("hover: {h}\n");
    }
    let c = &v["code"]["cursor"];
    s += &format!("cursor: {}:{}\n", c["line"], c["col"]);
    if let Some(t) = v["code"]["selection"]["text"].as_str() {
        s += &format!("selected: {t:?}\n");
    }
    // The preview's `[W, H]` (#148).
    let size = match (
        v["preview"]["size"][0].as_u64(),
        v["preview"]["size"][1].as_u64(),
    ) {
        (Some(w), Some(h)) => format!(" at {w}×{h}"),
        _ => String::new(),
    };
    s += &format!(
        "preview: {}{size}  on screen: {}\n",
        match v["preview"]["why"].as_str() {
            Some(why) => format!("- ({why})"),
            None => v["preview"]["output"].as_str().unwrap_or("-").to_string(),
        },
        list(&v["canvas"]["on_screen"])
    );
    // What build, F5 and Export write (#152, #215).
    if let Some(ex) = v["preview"]["exports"].as_array().filter(|a| !a.is_empty()) {
        let parts: Vec<String> = ex
            .iter()
            .map(|o| {
                let mut t = o["output"].as_str().unwrap_or("?").to_string();
                if let (Some(w), Some(h)) = (o["size"][0].as_u64(), o["size"][1].as_u64()) {
                    t += &format!(" {w}×{h}");
                }
                if o["export"] == false {
                    t += " (preview-only)";
                }
                t
            })
            .collect();
        s += &format!(
            "exports: {}
",
            parts.join(", ")
        );
    }
    let b = &v["bake"];
    if b.is_object() {
        s += &format!(
            "bake: {} {} ms",
            b["backend"].as_str().unwrap_or("?"),
            b["ms"]
        );
        if let Some(g) = b["gpu"].as_object() {
            s += &format!(
                " · {} ({}{}) · {} pipelines cached · health {}",
                g["adapter"].as_str().unwrap_or("?"),
                g["backend"].as_str().unwrap_or("?"),
                if g["software"] == true {
                    ", software"
                } else {
                    ""
                },
                g["cached_pipelines"],
                g["health"].as_str().unwrap_or("?"),
            );
        }
        if let Some(c) = b["compile"].as_str() {
            s += &format!(" · {c}");
        }
        if let Some(h) = b["hint"].as_str() {
            s += &format!(" · {h}");
        } else if let Some(n) = b["slow"].as_u64() {
            s += &format!(" · slow ({n} in a row): try `isoline session gpu-reset`");
        }
        s += "\n";
    }
    for d in v["diagnostics"].as_array().into_iter().flatten() {
        s += &format!(
            "{} {} {}:{} {}\n",
            d["severity"].as_str().unwrap_or(""),
            d["code"].as_str().unwrap_or(""),
            d["line"],
            d["col"],
            d["message"].as_str().unwrap_or("")
        );
    }
    s
}

/// The snapshot's path, and a warning when it is older than the buffer.
fn snapshot_text(v: &Value) -> String {
    let mut s = format!("{}\n", v["path"].as_str().unwrap_or(""));
    if v["stale"] == true {
        s += &format!(
            "warning: the image is of generation {}, older than the buffer's {}{}\n",
            v["generation"],
            v["current_generation"],
            match v["why"].as_str() {
                Some(w) => format!(" ({w})"),
                None => String::new(),
            }
        );
    }
    s
}

fn events_text(v: &Value) -> String {
    let mut s = String::new();
    for e in v["events"].as_array().into_iter().flatten() {
        let mut rest = e.clone();
        if let Value::Object(o) = &mut rest {
            for k in ["id", "kind", "actor", "time"] {
                o.remove(k);
            }
        }
        s += &format!(
            "{:>5} {}{} {}\n",
            e["id"],
            e["kind"].as_str().unwrap_or(""),
            e["actor"]
                .as_str()
                .map(|a| format!(" ({a})"))
                .unwrap_or_default(),
            rest
        );
    }
    s += &format!("counter {}\n", v["counter"]);
    s
}

/// `LINE[:COL]`, 1-based.
pub fn parse_line_col(s: &str) -> Result<(usize, usize), String> {
    let bad = || format!("expected LINE[:COL] (1-based), got `{s}`");
    let (l, c) = match s.split_once(':') {
        Some((l, c)) => (l, Some(c)),
        None => (s, None),
    };
    let l: usize = l.trim().parse().map_err(|_| bad())?;
    let c: usize = match c {
        Some(c) => c.trim().parse().map_err(|_| bad())?,
        None => 1,
    };
    if l == 0 || c == 0 {
        return Err(bad());
    }
    Ok((l, c))
}

/// A 1-based line and column.
pub type LineCol = (usize, usize);

/// `L1:C1-L2:C2`.
pub fn parse_range(s: &str) -> Result<(LineCol, LineCol), String> {
    let (a, b) = s
        .split_once('-')
        .ok_or_else(|| format!("expected L1:C1-L2:C2, got `{s}`"))?;
    let (a, b) = (parse_line_col(a)?, parse_line_col(b)?);
    if b < a {
        return Err(format!("`{s}` ends before it starts"));
    }
    Ok((a, b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_parse() {
        assert_eq!(parse_line_col("3"), Ok((3, 1)));
        assert_eq!(parse_line_col("3:7"), Ok((3, 7)));
        assert!(parse_line_col("0:1").is_err());
        assert!(parse_line_col("a").is_err());
        assert_eq!(parse_range("2:1-4:5"), Ok(((2, 1), (4, 5))));
        assert!(parse_range("4:1-2:1").is_err());
    }

    /// The state's preview line says the preview's size, `[W, H]` (#148).
    #[test]
    fn state_text_says_the_preview_size() {
        let v = serde_json::json!({
            "preview": {"output": "height", "size": [512, 256], "aspect": 2.0},
            "canvas": {"on_screen": []},
        });
        assert!(
            state_text(&v).contains("preview: height at 512×256  on screen"),
            "{}",
            state_text(&v)
        );
        let old = serde_json::json!({"preview": {"output": "height"}});
        assert!(state_text(&old).contains("preview: height  on screen"));
    }

    /// Each output's export settings (#152, #215).
    #[test]
    fn state_text_says_what_is_exported() {
        let v = serde_json::json!({
            "preview": {"output": "height", "exports": [
                {"output": "height", "export": true, "size": null},
                {"output": "albedo", "export": true, "size": [2048, 1024]},
                {"output": "debug", "export": false, "size": null},
            ]},
            "canvas": {"on_screen": []},
        });
        assert!(
            state_text(&v).contains(
                "exports: height, albedo 2048×1024, debug (preview-only)
"
            ),
            "{}",
            state_text(&v)
        );
    }
}
