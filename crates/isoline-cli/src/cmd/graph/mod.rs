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

#[derive(clap::Subcommand)]
pub enum GraphCmd {
    /// Every node (kind, subtitle, #[pos], flags, input rows and outputs),
    /// wire and diagnostic
    Show {
        file: PathBuf,
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        live: Live,
    },
    /// One node in full: its rows, code, span, help, deps and users
    Node {
        file: PathBuf,
        /// NAME, KIND:NAME (`out:height`) or uv@CONSUMER
        name: String,
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        live: Live,
    },
    /// The nodes upstream of NAME (what it reads), breadth first
    Deps {
        file: PathBuf,
        name: String,
        /// At most this many wires away (default: all)
        #[arg(long)]
        depth: Option<usize>,
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        live: Live,
    },
    /// The nodes downstream of NAME (what reads it), breadth first
    Users {
        file: PathBuf,
        name: String,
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
        file: PathBuf,
        name: String,
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        live: Live,
    },
    /// Add a palette entry (`fbm`, `empty block`, `param float`, `out`,
    /// `multiply`, a fn of the file) or a quick expression (`(_ + 7) / 4`)
    Add {
        file: PathBuf,
        entry: String,
        /// Name the new node (default: one derived from the entry)
        #[arg(long)]
        name: Option<String>,
        /// Canvas position X,Y (default: free space right of --from, else of the graph)
        #[arg(long, value_parser = xy, allow_hyphen_values = true)]
        at: Option<(i64, i64)>,
        /// Wire the new node from NODE[.OUTPUT], into its first input that takes it
        #[arg(long)]
        from: Option<String>,
        #[command(flatten)]
        out: EditOut,
    },
    /// Delete nodes by the editor's rules: their readers get a literal
    /// default; uv@CONSUMER deletes an implicit value's node
    Rm {
        file: PathBuf,
        #[arg(required = true)]
        names: Vec<String>,
        #[command(flatten)]
        out: EditOut,
    },
    /// Rename a node and every reference to it, scope-aware
    Rename {
        file: PathBuf,
        name: String,
        new: String,
        #[command(flatten)]
        out: EditOut,
    },
    /// Move a node to canvas position X,Y (snapped to the grid)
    Mv {
        file: PathBuf,
        name: String,
        #[arg(value_parser = xy, allow_hyphen_values = true)]
        at: (i64, i64),
        #[command(flatten)]
        out: EditOut,
    },
    /// Wire SRC[.OUTPUT] into DST.INPUT (or onto a plain node: DST); SRC may be uv or texel
    Wire {
        file: PathBuf,
        src: String,
        dst: String,
        #[command(flatten)]
        out: EditOut,
    },
    /// Remove the wire into DST.INPUT (or onto DST): the input reverts as in the editor
    Unwire {
        file: PathBuf,
        dst: String,
        /// Which source, when several are wired there
        #[arg(long)]
        from: Option<String>,
        #[command(flatten)]
        out: EditOut,
    },
    /// Set DST.INPUT to a literal, checked like the editor's widgets
    /// (`0.25`, `4`, `#ff8800`, `rgb8(255, 136, 0)`, `0.5, 0.5`)
    Set {
        file: PathBuf,
        dst: String,
        #[arg(allow_hyphen_values = true)]
        value: String,
        #[command(flatten)]
        out: EditOut,
    },
    /// Duplicate a node (and its own uv node), under a fresh name
    Dup {
        file: PathBuf,
        name: String,
        #[command(flatten)]
        out: EditOut,
    },
    /// Turn a let into a block
    Promote {
        file: PathBuf,
        name: String,
        #[command(flatten)]
        out: EditOut,
    },
    /// Turn a block back into lets
    Inline {
        file: PathBuf,
        name: String,
        #[command(flatten)]
        out: EditOut,
    },
    /// Turn a let into a pass: computed once on a grid, then sampled
    Materialise {
        file: PathBuf,
        name: String,
        #[command(flatten)]
        out: EditOut,
    },
    /// Turn a pass back into a plain let (drops its `with` settings)
    Dematerialise {
        file: PathBuf,
        name: String,
        #[command(flatten)]
        out: EditOut,
    },
    /// Collapse a node to its header (#[collapsed]); --off expands it
    Collapse {
        file: PathBuf,
        name: String,
        #[arg(long)]
        off: bool,
        #[command(flatten)]
        out: EditOut,
    },
    /// Show a node's thumbnail (#[preview]), of --output for a block; --off hides it
    Preview {
        file: PathBuf,
        name: String,
        #[arg(long)]
        output: Option<String>,
        #[arg(long)]
        off: bool,
        #[command(flatten)]
        out: EditOut,
    },
    /// Apply the edits listed in a JSON file (`-` for stdin), all or nothing
    Apply {
        file: PathBuf,
        edits: PathBuf,
        #[command(flatten)]
        out: EditOut,
    },
}

pub fn run(args: &GraphArgs) -> u8 {
    use GraphCmd as G;
    match &args.cmd {
        G::Show { file, json, live } => query(file, *json, live, |m, path| {
            Ok((query::show_json(m, path), query::show_text(m)))
        }),
        G::Node {
            file,
            name,
            json,
            live,
        } => query(file, *json, live, |m, path| {
            let i = m.find(name)?;
            Ok((query::node_full_json(m, i, path), query::node_text(m, i)))
        }),
        G::Deps {
            file,
            name,
            depth,
            json,
            live,
        } => query(file, *json, live, |m, path| {
            let i = m.find(name)?;
            Ok((
                query::traverse_json(m, i, true, *depth, path),
                query::traverse_text(m, i, true, *depth),
            ))
        }),
        G::Users {
            file,
            name,
            depth,
            json,
            live,
        } => query(file, *json, live, |m, path| {
            let i = m.find(name)?;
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
        } => edits(
            file,
            out,
            Ok(vec![Edit::Add {
                entry: entry.clone(),
                name: name.clone(),
                at: *at,
                from: from.clone(),
            }]),
        ),
        G::Rm { file, names, out } => edits(file, out, Ok(vec![Edit::Rm(names.clone())])),
        G::Rename {
            file,
            name,
            new,
            out,
        } => edits(
            file,
            out,
            Ok(vec![Edit::Rename {
                node: name.clone(),
                to: new.clone(),
            }]),
        ),
        G::Mv {
            file,
            name,
            at,
            out,
        } => edits(
            file,
            out,
            Ok(vec![Edit::Mv {
                node: name.clone(),
                at: *at,
            }]),
        ),
        G::Wire {
            file,
            src,
            dst,
            out,
        } => edits(
            file,
            out,
            Ok(vec![Edit::Wire {
                from: src.clone(),
                to: dst.clone(),
            }]),
        ),
        G::Unwire {
            file,
            dst,
            from,
            out,
        } => edits(
            file,
            out,
            Ok(vec![Edit::Unwire {
                to: dst.clone(),
                from: from.clone(),
            }]),
        ),
        G::Set {
            file,
            dst,
            value,
            out,
        } => edits(
            file,
            out,
            Ok(vec![Edit::Set {
                to: dst.clone(),
                value: value.clone(),
            }]),
        ),
        G::Dup { file, name, out } => edits(file, out, Ok(vec![Edit::Dup(name.clone())])),
        G::Promote { file, name, out } => edits(file, out, Ok(vec![Edit::Promote(name.clone())])),
        G::Inline { file, name, out } => edits(file, out, Ok(vec![Edit::Inline(name.clone())])),
        G::Materialise { file, name, out } => {
            edits(file, out, Ok(vec![Edit::Materialise(name.clone())]))
        }
        G::Dematerialise { file, name, out } => {
            edits(file, out, Ok(vec![Edit::Dematerialise(name.clone())]))
        }
        G::Collapse {
            file,
            name,
            off,
            out,
        } => edits(
            file,
            out,
            Ok(vec![Edit::Collapse {
                node: name.clone(),
                on: !off,
            }]),
        ),
        G::Preview {
            file,
            name,
            output,
            off,
            out,
        } => edits(
            file,
            out,
            Ok(vec![Edit::Preview {
                node: name.clone(),
                output: output.clone(),
                on: !off,
            }]),
        ),
        G::Apply {
            file,
            edits: list,
            out,
        } => edits(file, out, read_edits(list)),
    }
}

/// The edits of a `graph apply` file: a JSON list of edits, or an object
/// with one under `"edits"`. `Err` is a message and an exit code.
fn read_edits(path: &Path) -> Result<Vec<Edit>, (String, u8)> {
    if path.as_os_str() == "-" && crate::out::capturing() {
        return Err((
            "`-` (stdin) is not available here: give the edits in a file".into(),
            EXIT_USAGE,
        ));
    }
    let text = if path.as_os_str() == "-" {
        std::io::read_to_string(std::io::stdin())
    } else {
        std::fs::read_to_string(path)
    }
    .map_err(|e| (format!("{}: {e}", path.display()), EXIT_IO))?;
    let v: Value = serde_json::from_str(&text)
        .map_err(|e| (format!("{}: not JSON: {e}", path.display()), EXIT_USAGE))?;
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
                Some(json!({ "edit": index, "op": op })),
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
    let r = connect(out.live.session.as_deref(), Some(file))
        .and_then(|s| call_as(&s, out.as_.as_deref(), "edit", json!({"edits": edits})));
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
