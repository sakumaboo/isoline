//! `isoline graph`: inspect and edit a graph the way the editor does, for
//! agents and scripts (#101, docs/reference/session-protocol.md).
//!
//! Queries (`show`, `node`, `deps`, `users`, `doc`) print text, or one JSON
//! object with `--json`. Edits run the editor's own code
//! ([`isoline_edit`]); each writes formatted text that compiles with no new
//! errors, or fails without writing. `--dry-run` prints a unified diff
//! instead; `graph apply` runs a list of edits from a JSON file, all or
//! nothing.

pub mod diff;
pub mod edit;
pub mod model;
pub mod query;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::term::{MessageFormat, Term};
use crate::{EXIT_DIAGNOSTICS, EXIT_IO, EXIT_USAGE};
use edit::{Edit, Refused};
use model::Model;

#[derive(clap::Args)]
pub struct GraphArgs {
    #[command(subcommand)]
    pub cmd: GraphCmd,
}

/// Go through the running editor instead of the file on disk (#104).
#[derive(clap::Args, Clone, Debug, Default)]
pub struct Live {
    /// Work on the running editor's buffer (unsaved edits included)
    /// instead of the file: an edit becomes one undo step labelled
    /// "external: …" there (or with the --as name)
    #[arg(long)]
    pub live: bool,
    /// With --live: the editor, by pid or file (default: the one with FILE open)
    #[arg(long, value_name = "PID|FILE", requires = "live")]
    pub session: Option<String>,
}

/// Output flags of every edit.
#[derive(clap::Args, Clone, Debug, Default)]
pub struct EditOut {
    /// Don't write: print the change as a unified diff
    #[arg(long)]
    pub dry_run: bool,
    /// Print one JSON object: the edits made, new / changed / removed
    /// statements, and diagnostics (with --dry-run, the diff too)
    #[arg(long)]
    pub json: bool,
    #[command(flatten)]
    pub live: Live,
    /// With --live: who the edit is from, shown in the editor's undo label
    /// and event log (1-32 printable characters; default: external)
    #[arg(long = "as", value_name = "NAME", requires = "live")]
    pub as_: Option<String>,
}

fn xy(s: &str) -> Result<(i64, i64), String> {
    edit::parse_xy(s)
}

// Positional arguments are named as the fields of `graph apply` entries
// (`to`, `from`, `node`, `nodes`, …; #140), and each has a help string: the
// MCP tools' schemas are made from them.
#[derive(clap::Subcommand)]
pub enum GraphCmd {
    /// Every node (kind, subtitle, #[pos], flags, input rows and outputs),
    /// wire and diagnostic
    Show {
        /// The graph file (.isoline); with --live, the editor that has it open
        file: PathBuf,
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        live: Live,
    },
    /// The graph's source text: the file's, or with --live the editor's
    /// buffer (unsaved edits included)
    Text {
        /// The graph file (.isoline); with --live, the editor that has it open
        file: PathBuf,
        /// Print one JSON object: the text, and with --live the buffer's
        /// revision
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        live: Live,
    },
    /// One node in full: its rows, code, span, help, deps and users
    Node {
        /// The graph file (.isoline); with --live, the editor that has it open
        file: PathBuf,
        /// The node: NAME, KIND:NAME (`out:height`) or uv@CONSUMER
        node: String,
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        live: Live,
    },
    /// The nodes upstream of NODE (what it reads), breadth first
    Deps {
        /// The graph file (.isoline); with --live, the editor that has it open
        file: PathBuf,
        /// The node: NAME, KIND:NAME (`out:height`) or uv@CONSUMER
        node: String,
        /// At most this many wires away (default: all)
        #[arg(long)]
        depth: Option<usize>,
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        live: Live,
    },
    /// The nodes downstream of NODE (what reads it), breadth first
    Users {
        /// The graph file (.isoline); with --live, the editor that has it open
        file: PathBuf,
        /// The node: NAME, KIND:NAME (`out:height`) or uv@CONSUMER
        node: String,
        /// At most this many wires away (default: all)
        #[arg(long)]
        depth: Option<usize>,
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        live: Live,
    },
    /// The editor's help for a node of FILE, a fn of it, a builtin or uv / texel
    Doc {
        /// The graph file (.isoline); with --live, the editor that has it open
        file: PathBuf,
        /// A node or fn of FILE, a builtin (`fbm`), `uv` or `texel`
        name: String,
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        live: Live,
    },
    /// Add a palette entry (`fbm`, `empty block`, `param float`, `out`,
    /// `multiply`, a fn of the file) or a quick expression (`(_ + 7) / 4`)
    Add {
        /// The graph file (.isoline); with --live, the editor that has it open
        file: PathBuf,
        /// A palette entry (`fbm`, `worley`, `empty block`, `param float`,
        /// `out`, `multiply`, a fn of the file) or an expression, `_` for
        /// the --from input (`_ * 0.5`, `uv.x * 4`)
        entry: String,
        /// Name the new node (default: one derived from the entry)
        #[arg(long)]
        name: Option<String>,
        /// Canvas position X,Y (default: free space right of --from, else of the graph)
        #[arg(long, value_parser = xy, allow_hyphen_values = true)]
        at: Option<(i64, i64)>,
        /// Wire the new node from NODE[.OUTPUT], into its first input that takes
        /// its type as it is (else one that converts it, with a warning)
        #[arg(long)]
        from: Option<String>,
        #[command(flatten)]
        out: EditOut,
    },
    /// Delete nodes by the editor's rules: their readers get a literal
    /// default; uv@CONSUMER deletes an implicit value's node
    Rm {
        /// The graph file (.isoline); with --live, the editor that has it open
        file: PathBuf,
        /// The nodes to delete: NAME, KIND:NAME or uv@CONSUMER
        #[arg(required = true)]
        nodes: Vec<String>,
        #[command(flatten)]
        out: EditOut,
    },
    /// Rename a node and every reference to it, scope-aware
    Rename {
        /// The graph file (.isoline); with --live, the editor that has it open
        file: PathBuf,
        /// The node to rename
        node: String,
        /// Its new name
        to: String,
        #[command(flatten)]
        out: EditOut,
    },
    /// Move a node to canvas position X,Y (snapped to the grid)
    Mv {
        /// The graph file (.isoline); with --live, the editor that has it open
        file: PathBuf,
        /// The node to move: NAME, KIND:NAME or uv@CONSUMER
        node: String,
        /// The canvas position X,Y, in grid units (`120,-40`)
        #[arg(value_parser = xy, allow_hyphen_values = true)]
        at: (i64, i64),
        #[command(flatten)]
        out: EditOut,
    },
    /// Wire FROM[.OUTPUT] into TO.INPUT (or onto a plain node: TO); FROM may be uv, texel, pi or tau
    Wire {
        /// The graph file (.isoline); with --live, the editor that has it open
        file: PathBuf,
        /// The source: NODE or NODE.OUTPUT (its first output by default),
        /// or `uv` / `texel` for the target's own implicit value
        from: String,
        /// The target: NODE.INPUT for a node with input rows, else the
        /// plain node NODE (an `out`, a plain `let`)
        to: String,
        #[command(flatten)]
        out: EditOut,
    },
    /// Remove the wire into TO.INPUT (or onto TO): the input reverts as in the editor
    Unwire {
        /// The graph file (.isoline); with --live, the editor that has it open
        file: PathBuf,
        /// The wired input: NODE.INPUT, or a plain NODE
        to: String,
        /// Which source, when several are wired there
        #[arg(long)]
        from: Option<String>,
        #[command(flatten)]
        out: EditOut,
    },
    /// Set TO (NODE.INPUT) to a literal, checked like the editor's widgets
    /// (`0.25`, `4`, `#ff8800`, `rgb8(255, 136, 0)`, `0.5, 0.5`), or to an
    /// expression (`k * 2`, `fbm(uv) * 0.5`)
    Set {
        /// The graph file (.isoline); with --live, the editor that has it open
        file: PathBuf,
        /// The input: NODE.INPUT (`noise.freq`, `mask.soft`)
        to: String,
        /// The value: a literal of the input's type, an enum choice, or an
        /// expression (names other nodes, so it wires them)
        #[arg(allow_hyphen_values = true)]
        value: String,
        #[command(flatten)]
        out: EditOut,
    },
    /// Replace a node's code: its whole statement (`let a = …`, `block b(…)
    /// { … }`), or for a let, out, param or pass just the expression after
    /// `=`. Checked like every edit: the result must compile
    SetCode {
        /// The graph file (.isoline); with --live, the editor that has it open
        file: PathBuf,
        /// The node: NAME or KIND:NAME (`out:height`)
        node: String,
        /// The new code: a whole statement starting with its keyword, or an
        /// expression (`uv.y * k + 0.5`) for the value after `=`
        #[arg(allow_hyphen_values = true)]
        code: String,
        #[command(flatten)]
        out: EditOut,
    },
    /// Duplicate a node (and its own uv node), under a fresh name
    Dup {
        /// The graph file (.isoline); with --live, the editor that has it open
        file: PathBuf,
        /// The node to duplicate
        node: String,
        #[command(flatten)]
        out: EditOut,
    },
    /// Turn a let into a block
    Promote {
        /// The graph file (.isoline); with --live, the editor that has it open
        file: PathBuf,
        /// The let to promote
        node: String,
        #[command(flatten)]
        out: EditOut,
    },
    /// Turn a block back into lets
    Inline {
        /// The graph file (.isoline); with --live, the editor that has it open
        file: PathBuf,
        /// The block to inline
        node: String,
        #[command(flatten)]
        out: EditOut,
    },
    /// Turn a let into a pass: computed once on a grid, then sampled
    Materialise {
        /// The graph file (.isoline); with --live, the editor that has it open
        file: PathBuf,
        /// The let to materialise
        node: String,
        #[command(flatten)]
        out: EditOut,
    },
    /// Turn a pass back into a plain let (drops its `with` settings)
    Dematerialise {
        /// The graph file (.isoline); with --live, the editor that has it open
        file: PathBuf,
        /// The pass to turn back into a let
        node: String,
        #[command(flatten)]
        out: EditOut,
    },
    /// Collapse a node to its header (#[collapsed]); --off expands it
    Collapse {
        /// The graph file (.isoline); with --live, the editor that has it open
        file: PathBuf,
        /// The node to collapse
        node: String,
        /// Expand it instead
        #[arg(long)]
        off: bool,
        #[command(flatten)]
        out: EditOut,
    },
    /// Show a node's thumbnail (#[preview]), of --output for a block; --off hides it
    Preview {
        /// The graph file (.isoline); with --live, the editor that has it open
        file: PathBuf,
        /// The node
        node: String,
        /// The block output to show (default: its first)
        #[arg(long)]
        output: Option<String>,
        /// Hide the thumbnail instead
        #[arg(long)]
        off: bool,
        #[command(flatten)]
        out: EditOut,
    },
    /// Export an output, or with --off make it preview-only (#[export(false)])
    Export {
        /// The graph file (.isoline); with --live, the editor that has it open
        file: PathBuf,
        /// The `out` to export
        node: String,
        /// Make it preview-only: build, F5 and Export skip it
        #[arg(long)]
        off: bool,
        #[command(flatten)]
        out: EditOut,
    },
    /// Give an output its own export size (#[size(W, H)]); --off goes back to the bake size
    Size {
        /// The graph file (.isoline); with --live, the editor that has it open
        file: PathBuf,
        /// The `out` to size
        node: String,
        /// N or WxH
        #[arg(value_parser = crate::parse_size, required_unless_present = "off")]
        size: Option<(u32, u32)>,
        /// Use the bake size instead
        #[arg(long, conflicts_with = "size")]
        off: bool,
        #[command(flatten)]
        out: EditOut,
    },
    /// Apply a list of edits, all or nothing: inline JSON, a JSON file, or
    /// `-` for stdin
    Apply {
        /// The graph file (.isoline); with --live, the editor that has it open
        file: PathBuf,
        /// The edits: a JSON list (or {"edits": [...]}) written inline, the
        /// path of a file holding one, or `-` for stdin. Each edit is an
        /// object with "op" and the subcommand's arguments by name:
        /// {"op": "set", "to": "n.freq", "value": 8}, {"op": "wire", "from":
        /// "a", "to": "b.x"}, {"op": "set-code", "node": "a", "code": "…"}
        #[arg(allow_hyphen_values = true)]
        edits: String,
        #[command(flatten)]
        out: EditOut,
    },
}

pub fn run(args: &GraphArgs) -> u8 {
    use GraphCmd as G;
    let one = |file: &Path, out: &EditOut, e: Edit| edits(file, out, Ok(vec![e]));
    match &args.cmd {
        G::Show { file, json, live } => query(file, *json, live, |m, path| {
            Ok((query::show_json(m, path), query::show_text(m)))
        }),
        G::Text { file, json, live } => text(file, *json, live),
        G::Node {
            file,
            node,
            json,
            live,
        } => query(file, *json, live, |m, path| {
            let i = m.find(node)?;
            Ok((query::node_full_json(m, i, path), query::node_text(m, i)))
        }),
        G::Deps {
            file,
            node,
            depth,
            json,
            live,
        } => query(file, *json, live, |m, path| {
            let i = m.find(node)?;
            Ok((
                query::traverse_json(m, i, true, *depth, path),
                query::traverse_text(m, i, true, *depth),
            ))
        }),
        G::Users {
            file,
            node,
            depth,
            json,
            live,
        } => query(file, *json, live, |m, path| {
            let i = m.find(node)?;
            Ok((
                query::traverse_json(m, i, false, *depth, path),
                query::traverse_text(m, i, false, *depth),
            ))
        }),
        G::Doc {
            file,
            name,
            json,
            live,
        } => query(file, *json, live, |m, path| {
            let (what, text) = query::doc(m, name)
                .ok_or_else(|| format!("no node, fn or builtin named `{name}`"))?;
            Ok((
                json!({
                    "schema": query::SCHEMA, "file": path, "name": name,
                    "found": what, "text": text,
                }),
                format!("{text}\n"),
            ))
        }),
        G::Add {
            file,
            entry,
            name,
            at,
            from,
            out,
        } => one(
            file,
            out,
            Edit::Add {
                entry: entry.clone(),
                name: name.clone(),
                at: *at,
                from: from.clone(),
            },
        ),
        G::Rm { file, nodes, out } => one(file, out, Edit::Rm(nodes.clone())),
        G::Rename {
            file,
            node,
            to,
            out,
        } => one(
            file,
            out,
            Edit::Rename {
                node: node.clone(),
                to: to.clone(),
            },
        ),
        G::Mv {
            file,
            node,
            at,
            out,
        } => one(
            file,
            out,
            Edit::Mv {
                node: node.clone(),
                at: *at,
            },
        ),
        G::Wire {
            file,
            from,
            to,
            out,
        } => one(
            file,
            out,
            Edit::Wire {
                from: from.clone(),
                to: to.clone(),
            },
        ),
        G::Unwire {
            file,
            to,
            from,
            out,
        } => one(
            file,
            out,
            Edit::Unwire {
                to: to.clone(),
                from: from.clone(),
            },
        ),
        G::Set {
            file,
            to,
            value,
            out,
        } => one(
            file,
            out,
            Edit::Set {
                to: to.clone(),
                value: value.clone(),
            },
        ),
        G::SetCode {
            file,
            node,
            code,
            out,
        } => one(
            file,
            out,
            Edit::SetCode {
                node: node.clone(),
                code: code.clone(),
            },
        ),
        G::Dup { file, node, out } => one(file, out, Edit::Dup(node.clone())),
        G::Promote { file, node, out } => one(file, out, Edit::Promote(node.clone())),
        G::Inline { file, node, out } => one(file, out, Edit::Inline(node.clone())),
        G::Materialise { file, node, out } => one(file, out, Edit::Materialise(node.clone())),
        G::Dematerialise { file, node, out } => one(file, out, Edit::Dematerialise(node.clone())),
        G::Collapse {
            file,
            node,
            off,
            out,
        } => one(
            file,
            out,
            Edit::Collapse {
                node: node.clone(),
                on: !off,
            },
        ),
        G::Preview {
            file,
            node,
            output,
            off,
            out,
        } => one(
            file,
            out,
            Edit::Preview {
                node: node.clone(),
                output: output.clone(),
                on: !off,
            },
        ),
        G::Export {
            file,
            node,
            off,
            out,
        } => one(
            file,
            out,
            Edit::Export {
                node: node.clone(),
                on: !off,
            },
        ),
        G::Size {
            file,
            node,
            size,
            off,
            out,
        } => one(
            file,
            out,
            Edit::Size {
                node: node.clone(),
                size: if *off { None } else { *size },
            },
        ),
        G::Apply {
            file,
            edits: list,
            out,
        } => edits(file, out, read_edits(list)),
    }
}

/// `graph text`: the file's text, or the editor's buffer with `--live`.
fn text(file: &Path, json: bool, live: &Live) -> u8 {
    let path = crate::cmd::display_path(file);
    let (text, revision) = if live.live {
        use crate::cmd::session::{call, connect};
        let r =
            connect(live.session.as_deref(), Some(file)).and_then(|s| call(&s, "text", json!({})));
        match r {
            Ok(r) => (
                r["text"].as_str().unwrap_or_default().to_string(),
                r.get("revision").cloned(),
            ),
            Err(f) => return f.report(json),
        }
    } else {
        match read(file, json) {
            Ok(t) => (t, None),
            Err(code) => return code,
        }
    };
    if json {
        let mut v = json!({
            "schema": query::SCHEMA, "file": path, "live": live.live, "text": text,
        });
        if let Some(r) = revision {
            v["revision"] = r;
        }
        outln!("{v}");
    } else {
        out!("{text}");
    }
    0
}

/// The edits of `graph apply`: a JSON list of edits, or an object with one
/// under `"edits"`, written inline (text starting with `[` or `{`), in a
/// file, or on stdin (`-`). `Err` is a message and an exit code.
fn read_edits(arg: &str) -> Result<Vec<Edit>, (String, u8)> {
    let t = arg.trim_start();
    let (text, what) = if t.starts_with('[') || t.starts_with('{') {
        (arg.to_string(), "the edits".to_string())
    } else if arg == "-" {
        if crate::out::capturing() {
            return Err((
                "`-` (stdin) is not available here: give the edits inline, as a JSON list".into(),
                EXIT_USAGE,
            ));
        }
        let t = std::io::read_to_string(std::io::stdin())
            .map_err(|e| (format!("stdin: {e}"), EXIT_IO))?;
        (t, "stdin".to_string())
    } else {
        let t = std::fs::read_to_string(arg).map_err(|e| (format!("{arg}: {e}"), EXIT_IO))?;
        (t, arg.to_string())
    };
    let v: Value =
        serde_json::from_str(&text).map_err(|e| (format!("{what}: not JSON: {e}"), EXIT_USAGE))?;
    let list = match &v {
        Value::Array(a) => a,
        Value::Object(o) => match o.get("edits") {
            Some(Value::Array(a)) => a,
            _ => {
                return Err((
                    "expected a list of edits, or {\"edits\": [...]}".into(),
                    EXIT_USAGE,
                ));
            }
        },
        _ => {
            return Err((
                "expected a list of edits, or {\"edits\": [...]}".into(),
                EXIT_USAGE,
            ));
        }
    };
    list.iter()
        .enumerate()
        .map(|(i, e)| Edit::from_json(e).map_err(|m| (format!("edit {}: {m}", i + 1), EXIT_USAGE)))
        .collect()
}

/// Print an error: `{"schema": 1, "ok": false, "type": "error", …}` on
/// stdout with `--json`, else on stderr.
fn fail(json: bool, msg: &str, code: u8, extra: Option<Value>) -> u8 {
    if json {
        let mut v = json!({
            "schema": query::SCHEMA, "ok": false, "type": "error", "message": msg,
        });
        if let Some(Value::Object(o)) = extra {
            for (k, x) in o {
                v[k] = x;
            }
        }
        outln!("{v}");
    } else {
        Term::new(MessageFormat::Human).verb("error", msg);
    }
    code
}

fn read(file: &Path, json: bool) -> Result<String, u8> {
    std::fs::read_to_string(file).map_err(|e| {
        fail(
            json,
            &format!("{}: {e}", crate::cmd::display_path(file)),
            EXIT_IO,
            None,
        )
    })
}

/// Run a query: `f` gives its JSON and its text.
fn query(
    file: &Path,
    json: bool,
    live: &Live,
    f: impl FnOnce(&Model, &str) -> Result<(Value, String), String>,
) -> u8 {
    let text = if live.live {
        match live_text(file, live) {
            Ok(t) => t,
            Err(f) => return f.report(json),
        }
    } else {
        match read(file, json) {
            Ok(t) => t,
            Err(code) => return code,
        }
    };
    let path = crate::cmd::display_path(file);
    let m = Model::new(text, Some(file));
    match f(&m, &path) {
        Ok((v, t)) => {
            if json {
                outln!("{v}");
            } else {
                out!("{t}");
            }
            0
        }
        Err(e) => fail(json, &e, EXIT_USAGE, None),
    }
}

/// Run edits on `file`: write the result, or with `--dry-run` print its
/// diff; refuse (writing nothing) when an edit fails or the result has new
/// errors.
fn edits(file: &Path, out: &EditOut, list: Result<Vec<Edit>, (String, u8)>) -> u8 {
    let list = match list {
        Ok(l) => l,
        Err((msg, code)) => return fail(out.json, &msg, code, None),
    };
    if let Some(name) = &out.as_
        && let Err(m) = isoline_session::check_actor(name)
    {
        return fail(out.json, &format!("--as: {m}"), EXIT_USAGE, None);
    }
    if out.live.live && !out.dry_run {
        return live_edits(file, out, &list);
    }
    let text = if out.live.live {
        match live_text(file, &out.live) {
            Ok(t) => t,
            Err(f) => return f.report(out.json),
        }
    } else {
        match read(file, out.json) {
            Ok(t) => t,
            Err(code) => return code,
        }
    };
    let path = crate::cmd::display_path(file);
    let term = Term::new(MessageFormat::Human);
    match edit::apply(&text, Some(file), &list) {
        Ok(a) => {
            let diff = diff::unified(&path, &text, &a.text);
            if !out.dry_run
                && a.text != text
                && let Err(e) = std::fs::write(file, &a.text)
            {
                return fail(out.json, &format!("{path}: {e}"), EXIT_IO, None);
            }
            let written = !out.dry_run && a.text != text;
            if out.json {
                let mut v = edit::applied_json(&a, &path, written, out.dry_run.then_some(&*diff));
                let m = Model::new(a.text.clone(), Some(file));
                v["diagnostics"] = json!(query::diagnostics_json(&m, &path));
                outln!("{v}");
            } else {
                if out.dry_run {
                    out!("{diff}");
                }
                for s in &a.steps {
                    term.verb("edited", format!("{}{}", s.label, s.note));
                }
                if written {
                    term.verb("wrote", &path);
                } else if a.text == text {
                    term.verb("note", "no change");
                }
            }
            0
        }
        Err(Refused::Edit { index, op, message }) => {
            let msg = if list.len() > 1 {
                format!("edit {} ({op}): {message}; nothing was written", index + 1)
            } else {
                format!("{message}; nothing was written")
            };
            fail(
                out.json,
                &msg,
                EXIT_DIAGNOSTICS,
                Some(json!({ "edit": index, "op": op, "code": edit::refusal_code(&message) })),
            )
        }
        Err(Refused::Errors { text: bad }) => {
            let m = Model::new(bad, Some(file));
            let diags = query::diagnostics_json(&m, &path);
            if !out.json {
                for d in m.compiled.diagnostics.iter().filter(|d| d.is_error()) {
                    term.diagnostic(d, &path, &m.text);
                }
            }
            fail(
                out.json,
                "the result would not compile; nothing was written",
                EXIT_DIAGNOSTICS,
                Some(json!({ "diagnostics": diags })),
            )
        }
    }
}

/// The running editor's buffer of `file` (or `--session`'s).
fn live_text(file: &Path, live: &Live) -> Result<String, crate::cmd::session::Failed> {
    use crate::cmd::session::{call, connect};
    let s = connect(live.session.as_deref(), Some(file))?;
    let r = call(&s, "text", json!({}))?;
    Ok(r["text"].as_str().unwrap_or_default().to_string())
}

/// `--live`: send the edits to the running editor, which applies them to
/// its buffer as one undo step (refusing them as a CLI edit would, or when
/// they touch what the user is typing in).
fn live_edits(file: &Path, out: &EditOut, list: &[Edit]) -> u8 {
    use crate::cmd::session::{call_as, connect};
    let edits: Vec<Value> = list.iter().map(Edit::to_json).collect();
    let r = connect(out.live.session.as_deref(), Some(file)).and_then(|s| {
        let r = call_as(&s, out.as_.as_deref(), "edit", json!({"edits": edits}))?;
        // Later session commands that name no editor follow this one (#142).
        if let Ok(d) = isoline_session::dir::dir() {
            let _ = isoline_session::dir::note_live(&d, &s);
        }
        Ok(r)
    });
    match r {
        Ok(v) => {
            if out.json {
                outln!("{v}");
            } else {
                let term = Term::new(MessageFormat::Human);
                for e in v["edits"].as_array().into_iter().flatten() {
                    let note = e["note"].as_str().unwrap_or("");
                    let note = if note.is_empty() {
                        String::new()
                    } else {
                        format!(" · {note}")
                    };
                    term.verb(
                        "edited",
                        format!("{}{note}", e["label"].as_str().unwrap_or("")),
                    );
                }
                if v["changed_text"] == true {
                    term.verb(
                        "live",
                        "applied in the editor as one undo step (u undoes it)",
                    );
                } else {
                    term.verb("note", "no change");
                }
            }
            0
        }
        Err(f) => {
            if !out.json {
                for d in f.response["error"]["diagnostics"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    errln!(
                        "  {} {}:{}: {}",
                        d["code"].as_str().unwrap_or(""),
                        d["line"],
                        d["col"],
                        d["message"].as_str().unwrap_or("")
                    );
                }
            }
            f.report(out.json)
        }
    }
}
