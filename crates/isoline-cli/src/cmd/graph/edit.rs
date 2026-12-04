//! `isoline graph` edits. Each [`Edit`] runs the same `isoline-edit` call
//! as the editor action it mirrors; [`apply`] runs a list of them on a text,
//! all or nothing, then formats it (when it was formatted) and checks that
//! it compiles with no new errors.

use std::path::Path;

use isoline_edit::actions::{self, Replaced, Wire};
use isoline_edit::graph::Binding;
use isoline_edit::literal::{self, Hex, Lit};
use isoline_edit::placement::{self, PreviewAttr};
use isoline_edit::{instances, palette, ports, quick, refactor};
use isoline_lang::ast::StmtKind;
use serde_json::{Value, json};

use super::model::{Model, compile, display_name, input, output, port_spec};

/// One structural edit, as a subcommand or an entry of `graph apply`.
#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    /// A palette entry (`fbm`, `empty block`, `param float`, `out`,
    /// `multiply`, a `fn` of the file) or a quick expression (`(_ + 7) / 4`).
    Add {
        entry: String,
        name: Option<String>,
        at: Option<(i64, i64)>,
        from: Option<String>,
    },
    Rm(Vec<String>),
    Rename {
        node: String,
        to: String,
    },
    Mv {
        node: String,
        at: (i64, i64),
    },
    Wire {
        from: String,
        to: String,
    },
    Unwire {
        to: String,
        from: Option<String>,
    },
    Set {
        to: String,
        value: String,
    },
    Dup(String),
    Promote(String),
    Inline(String),
    /// `let` → `pass` (#79).
    Materialise(String),
    /// `pass` → `let` (#79).
    Dematerialise(String),
    Collapse {
        node: String,
        on: bool,
    },
    Preview {
        node: String,
        output: Option<String>,
        on: bool,
    },
    /// Export an `out`, or make it preview-only (`#[export(false)]`, #152).
    Export {
        node: String,
        on: bool,
    },
    /// An `out`'s own size (`#[size(W, H)]`, #215); `None` is the bake size.
    Size {
        node: String,
        size: Option<(u32, u32)>,
    },
    /// Replace a node's code (#140): a whole statement (`let a = …`,
    /// `block b(…) { … }`), or for a `let`, `out`, `param`, `pass` or `set`
    /// just the expression after `=`.
    SetCode {
        node: String,
        code: String,
    },
}

/// The fields each op takes in a `graph apply` entry, besides `"op"`.
pub const OP_FIELDS: &[(&str, &[&str])] = &[
    ("add", &["entry", "name", "at", "from"]),
    ("rm", &["nodes"]),
    ("rename", &["node", "to"]),
    ("mv", &["node", "at"]),
    ("wire", &["from", "to"]),
    ("unwire", &["to", "from"]),
    ("set", &["to", "value"]),
    ("set-code", &["node", "code"]),
    ("dup", &["node"]),
    ("promote", &["node"]),
    ("inline", &["node"]),
    ("materialise", &["node"]),
    ("dematerialise", &["node"]),
    ("collapse", &["node", "on"]),
    ("preview", &["node", "output", "on"]),
    ("export", &["node", "on"]),
    ("size", &["node", "size", "on"]),
];

/// Other names a field is accepted under, as the `graph` subcommands used
/// to call their arguments (`dst`, `src`, `new`, …): `(op, alias, field)`.
const FIELD_ALIASES: &[(&str, &str, &str)] = &[
    ("set", "dst", "to"),
    ("wire", "src", "from"),
    ("wire", "dst", "to"),
    ("unwire", "dst", "to"),
    ("unwire", "src", "from"),
    ("rename", "name", "node"),
    ("rename", "new", "to"),
    ("mv", "name", "node"),
    ("rm", "node", "nodes"),
    ("rm", "names", "nodes"),
    ("set-code", "name", "node"),
    ("dup", "name", "node"),
    ("promote", "name", "node"),
    ("inline", "name", "node"),
    ("materialise", "name", "node"),
    ("dematerialise", "name", "node"),
    ("collapse", "name", "node"),
    ("preview", "name", "node"),
    ("export", "name", "node"),
    ("size", "name", "node"),
];

/// The error code of a refusal `message`: `not_found` when something it
/// names does not exist (a node, an input or output, a palette entry),
/// else `refused`.
pub fn refusal_code(message: &str) -> &'static str {
    let m = message;
    let not_found = m.starts_with("no node named")
        || m.starts_with("no palette entry")
        || (m.starts_with("no `") && m.contains("` node of `"))
        || m.contains("` has no input `")
        || m.contains("` has no output `")
        || m.starts_with("nothing is wired into");
    if not_found { "not_found" } else { "refused" }
}

impl Edit {
    /// The edit's name in `graph apply` files and JSON results.
    pub fn op(&self) -> &'static str {
        match self {
            Edit::Add { .. } => "add",
            Edit::Rm(_) => "rm",
            Edit::Rename { .. } => "rename",
            Edit::Mv { .. } => "mv",
            Edit::Wire { .. } => "wire",
            Edit::Unwire { .. } => "unwire",
            Edit::Set { .. } => "set",
            Edit::Dup(_) => "dup",
            Edit::Promote(_) => "promote",
            Edit::Inline(_) => "inline",
            Edit::Materialise(_) => "materialise",
            Edit::Dematerialise(_) => "dematerialise",
            Edit::Collapse { .. } => "collapse",
            Edit::Preview { .. } => "preview",
            Edit::Export { .. } => "export",
            Edit::Size { .. } => "size",
            Edit::SetCode { .. } => "set-code",
        }
    }

    /// An entry of a `graph apply` file: an object with `"op"` and the
    /// subcommand's arguments by name (docs/reference/session-protocol.md).
    pub fn from_json(v: &Value) -> Result<Edit, String> {
        let op = v
            .get("op")
            .and_then(Value::as_str)
            .ok_or("every edit needs an \"op\"")?;
        let op = match op {
            "set_code" | "code" => "set-code",
            o => o,
        };
        let Some((_, fields)) = OP_FIELDS.iter().find(|(o, _)| *o == op) else {
            let ops: Vec<&str> = OP_FIELDS.iter().map(|(o, _)| *o).collect();
            let mut msg = format!("unknown op `{op}`");
            if let Some(s) = isoline_lang::diag::suggest(op, ops.iter().copied()) {
                msg.push_str(&format!("; did you mean `{s}`?"));
            }
            msg.push_str(&format!(" (ops: {})", ops.join(", ")));
            return Err(msg);
        };
        // Take the aliases, and refuse a field the op does not take, listing
        // the ones it does.
        let mut norm = serde_json::Map::new();
        for (k, x) in v.as_object().into_iter().flatten() {
            if k == "op" {
                continue;
            }
            let field = FIELD_ALIASES
                .iter()
                .find(|(o, a, _)| *o == op && a == k)
                .map_or(k.as_str(), |(_, _, f)| f);
            if !fields.contains(&field) {
                return Err(format!(
                    "`{op}` takes no field \"{k}\" (it takes: {})",
                    fields.join(", ")
                ));
            }
            if norm.insert(field.to_string(), x.clone()).is_some() {
                return Err(format!(
                    "`{op}`: \"{field}\" is given twice (\"{k}\" is another name for it)"
                ));
            }
        }
        let v = &Value::Object(norm);
        let s = |k: &str| -> Result<String, String> {
            v.get(k)
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| format!("`{op}` needs \"{k}\" (a string)"))
        };
        let opt = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        let on = || v.get("on").and_then(Value::as_bool).unwrap_or(true);
        let at = |k: &str| -> Result<Option<(i64, i64)>, String> {
            match v.get(k) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::Array(a)) if a.len() == 2 => {
                    let n = |x: &Value| {
                        x.as_f64()
                            .map(|f| f.round() as i64)
                            .ok_or_else(|| format!("`{op}`: \"{k}\" is [x, y]"))
                    };
                    Ok(Some((n(&a[0])?, n(&a[1])?)))
                }
                Some(Value::String(t)) => parse_xy(t).map(Some),
                Some(_) => Err(format!("`{op}`: \"{k}\" is [x, y]")),
            }
        };
        Ok(match op {
            "add" => Edit::Add {
                entry: s("entry")?,
                name: opt("name"),
                at: at("at")?,
                from: opt("from"),
            },
            "rm" => Edit::Rm(match v.get("nodes").or_else(|| v.get("node")) {
                Some(Value::String(n)) => vec![n.clone()],
                Some(Value::Array(a)) => a
                    .iter()
                    .map(|x| x.as_str().map(str::to_string))
                    .collect::<Option<_>>()
                    .ok_or("`rm`: \"nodes\" is a list of names")?,
                _ => return Err("`rm` needs \"nodes\"".into()),
            }),
            "rename" => Edit::Rename {
                node: s("node")?,
                to: s("to")?,
            },
            "mv" => Edit::Mv {
                node: s("node")?,
                at: at("at")?.ok_or("`mv` needs \"at\": [x, y]")?,
            },
            "wire" => Edit::Wire {
                from: s("from")?,
                to: s("to")?,
            },
            "unwire" => Edit::Unwire {
                to: s("to")?,
                from: opt("from"),
            },
            "set" => Edit::Set {
                to: s("to")?,
                value: match v.get("value") {
                    Some(Value::String(t)) => t.clone(),
                    Some(Value::Number(n)) => n.to_string(),
                    _ => return Err("`set` needs \"value\"".into()),
                },
            },
            "dup" => Edit::Dup(s("node")?),
            "promote" => Edit::Promote(s("node")?),
            "inline" => Edit::Inline(s("node")?),
            "materialise" => Edit::Materialise(s("node")?),
            "dematerialise" => Edit::Dematerialise(s("node")?),
            "collapse" => Edit::Collapse {
                node: s("node")?,
                on: on(),
            },
            "preview" => Edit::Preview {
                node: s("node")?,
                output: opt("output"),
                on: on(),
            },
            "export" => Edit::Export {
                node: s("node")?,
                on: on(),
            },
            // `"size": "2048x1024"`, `[2048, 1024]` or `512`; `"on": false`
            // goes back to the bake size.
            "size" => Edit::Size {
                node: s("node")?,
                size: if !on() {
                    None
                } else {
                    let bad = || {
                        "`size` needs \"size\": \"WxH\", [W, H] or N, or \"on\": false".to_string()
                    };
                    let side = |x: &Value| {
                        x.as_u64()
                            .filter(|n| {
                                (1..=u64::from(isoline_lang::outputs::MAX_SIDE)).contains(n)
                            })
                            .map(|n| n as u32)
                    };
                    Some(match v.get("size") {
                        Some(Value::String(t)) => crate::parse_size(t)?,
                        Some(Value::Array(a)) if a.len() == 2 => {
                            (side(&a[0]).ok_or_else(bad)?, side(&a[1]).ok_or_else(bad)?)
                        }
                        Some(n @ Value::Number(_)) => {
                            let n = side(n).ok_or_else(bad)?;
                            (n, n)
                        }
                        _ => return Err(bad()),
                    })
                },
            },
            "set-code" => Edit::SetCode {
                node: s("node")?,
                code: s("code")?,
            },
            other => return Err(format!("unknown op `{other}`")),
        })
    }
}

impl Edit {
    /// The edit as a `graph apply` entry; [`Edit::from_json`] reads it back.
    /// `graph … --live` sends it to the running editor (#104).
    pub fn to_json(&self) -> Value {
        let mut v = match self {
            Edit::Add {
                entry,
                name,
                at,
                from,
            } => json!({"entry": entry, "name": name, "at": at.map(|(x, y)| [x, y]), "from": from}),
            Edit::Rm(n) => json!({"nodes": n}),
            Edit::Rename { node, to } => json!({"node": node, "to": to}),
            Edit::Mv { node, at } => json!({"node": node, "at": [at.0, at.1]}),
            Edit::Wire { from, to } => json!({"from": from, "to": to}),
            Edit::Unwire { to, from } => json!({"to": to, "from": from}),
            Edit::Set { to, value } => json!({"to": to, "value": value}),
            Edit::Dup(n)
            | Edit::Promote(n)
            | Edit::Inline(n)
            | Edit::Materialise(n)
            | Edit::Dematerialise(n) => json!({"node": n}),
            Edit::Collapse { node, on } => json!({"node": node, "on": on}),
            Edit::Preview { node, output, on } => {
                json!({"node": node, "output": output, "on": on})
            }
            Edit::Export { node, on } => json!({"node": node, "on": on}),
            Edit::Size { node, size } => match size {
                Some((w, h)) => json!({"node": node, "size": format!("{w}x{h}")}),
                None => json!({"node": node, "on": false}),
            },
            Edit::SetCode { node, code } => json!({"node": node, "code": code}),
        };
        if let Value::Object(o) = &mut v {
            o.retain(|_, x| !x.is_null());
        }
        v["op"] = json!(self.op());
        v
    }
}

/// `X,Y` (or `X Y`) as grid units.
pub fn parse_xy(s: &str) -> Result<(i64, i64), String> {
    let parts: Vec<&str> = s
        .split([',', ' '])
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    let n = |p: &str| {
        p.parse::<f64>()
            .map(|f| f.round() as i64)
            .map_err(|_| format!("expected X,Y, got `{s}`"))
    };
    match parts.as_slice() {
        [x, y] => Ok((n(x)?, n(y)?)),
        _ => Err(format!("expected X,Y, got `{s}`")),
    }
}

/// What one edit did.
#[derive(Clone, Debug)]
pub struct Step {
    pub op: &'static str,
    /// The editor's undo label, e.g. `connected a → b.x`.
    pub label: String,
    /// Extra detail, e.g. ` · moved a above b`.
    pub note: String,
}

/// Apply `e` to `text` (the file at `path`): the new text and what it did,
/// or why it was refused.
pub fn apply_one(text: &str, path: Option<&Path>, e: &Edit) -> Result<(String, Step), String> {
    let m = Model::new(text.to_string(), path);
    let step = |label: String, note: String| Step {
        op: e.op(),
        label,
        note,
    };
    let done = |t: String, label: String| Ok((t, step(label, String::new())));
    let needs_parse = || {
        if m.parses() {
            Ok(())
        } else {
            Err("fix the parse error first".to_string())
        }
    };
    match e {
        Edit::Add {
            entry,
            name,
            at,
            from,
        } => {
            needs_parse()?;
            let (t, new, label, warn) = add(&m, entry, *at, from.as_deref())?;
            let done = |t: String, label: String| Ok((t, step(label, warn.clone())));
            match name {
                Some(n) if *n != new => {
                    let c = compile(&t, path);
                    let s = c
                        .file
                        .stmts
                        .iter()
                        .position(|s| s.name.name == new)
                        .ok_or("the new node is gone")?;
                    let t = refactor::rename(&t, &c, s, n)?;
                    done(t, label.replacen(&new, n, 1))
                }
                _ => done(t, label),
            }
        }
        Edit::Rm(names) => {
            // Implicit-value nodes first (#108), then the statements (#17),
            // as the editor's cut does.
            let mut implicit = Vec::new();
            let mut stmts = Vec::new();
            for n in names {
                let i = m.find(n)?;
                let node = &m.graph.nodes[i];
                match instances::target(&m.graph, i) {
                    Some(t) => implicit.push(t),
                    None => stmts.push(node.stmt.ok_or_else(|| {
                        format!("`{n}` is not saved in the text; there is nothing to delete")
                    })?),
                }
            }
            let t = instances::delete(text, &implicit)?;
            let (t, label, note) = if stmts.is_empty() {
                (t, format!("deleted {}", names.join(", ")), String::new())
            } else {
                let c = compile(&t, path);
                let d = refactor::delete(&t, &c, &stmts, &|_, _| None)?;
                let note = if d.reset.is_empty() {
                    String::new()
                } else {
                    format!(" · reset {}", d.reset.join(", "))
                };
                (d.text, format!("deleted {}", names.join(", ")), note)
            };
            Ok((t, step(label, note)))
        }
        Edit::Rename { node, to } => {
            let s = m.stmt(node)?;
            let t = refactor::rename(text, &m.compiled, s, to)?;
            done(t, format!("renamed {node} → {to}"))
        }
        Edit::Mv { node, at } => {
            let i = m.find(node)?;
            let n = &m.graph.nodes[i];
            let at = (placement::snap(at.0 as f32), placement::snap(at.1 as f32));
            let t = if n.instance.is_some() {
                let (owner, name) = instances::target(&m.graph, i).ok_or("no consumer")?;
                instances::apply(text, &[instances::Change::Set { owner, name, at }])
            } else {
                let s = n
                    .stmt
                    .ok_or_else(|| format!("`{node}` is not in the text"))?;
                placement::set_positions(text, m.file(), &[(s, at.0, at.1)])
            };
            done(t, format!("moved {node}"))
        }
        Edit::Wire { from, to } => {
            needs_parse()?;
            wire(&m, from, to)
        }
        Edit::Unwire { to, from } => {
            needs_parse()?;
            unwire(&m, to, from.as_deref())
        }
        Edit::Set { to, value } => {
            needs_parse()?;
            let (node, arg) = port_spec(to);
            let arg = arg.ok_or_else(|| format!("write NODE.INPUT, not `{to}`"))?;
            let i = m.find(node)?;
            let k = input(&m.graph, i, arg)?;
            let n = &m.graph.nodes[i];
            let lit = typed_value(&n.inputs[k], value)?;
            let (label, r) = actions::set_value(text, m.file(), n, k, &lit)
                .ok_or_else(|| format!("`{node}` has no statement"))?;
            Ok((r?, step(label, String::new())))
        }
        Edit::Dup(node) => {
            let s = m.stmt(node)?;
            let d = refactor::duplicate(text, m.file(), &[(s, None)])?;
            let label = format!("duplicated {node} as {}", d.names.join(", "));
            Ok((d.text, step(label, String::new())))
        }
        Edit::Promote(node) => {
            let s = m.stmt(node)?;
            let t = refactor::promote(text, &m.compiled, s)?;
            done(t, format!("promoted {node} to a block"))
        }
        Edit::Inline(node) => {
            let s = m.stmt(node)?;
            let t = refactor::inline(text, &m.compiled, s)?;
            done(t, format!("inlined {node}"))
        }
        Edit::Materialise(node) => {
            let s = m.stmt(node)?;
            let t = isoline_edit::passes::materialise(text, &m.compiled, s)?;
            done(t, format!("materialised {node} as a pass"))
        }
        Edit::Dematerialise(node) => {
            let s = m.stmt(node)?;
            let t = isoline_edit::passes::make_plain(text, &m.compiled, s)?;
            done(t, format!("made {node} a plain let"))
        }
        Edit::Collapse { node, on } => {
            let s = m.stmt(node)?;
            let t = placement::set_flag(text, m.file(), s, "collapsed", *on);
            let verb = if *on { "collapsed" } else { "expanded" };
            done(t, format!("{verb} {node}"))
        }
        Edit::Preview { node, output, on } => {
            let i = m.find(node)?;
            let s = m.stmt(node)?;
            let want = match (on, output) {
                (false, _) => PreviewAttr::Off,
                (true, None) => PreviewAttr::On(None),
                (true, Some(o)) => {
                    // The first output is plain `#[preview]`, as in the
                    // node's menu.
                    let k = super::model::output(&m.graph, i, Some(o))?;
                    PreviewAttr::On((k > 0).then(|| o.clone()))
                }
            };
            let label = match &want {
                PreviewAttr::Off => format!("hid preview on {node}"),
                PreviewAttr::On(None) => format!("showed preview on {node}"),
                PreviewAttr::On(Some(o)) => format!("showed preview of {node}.{o}"),
            };
            done(placement::set_preview(text, m.file(), s, &want), label)
        }
        Edit::Export { node, on } => {
            let s = out_stmt(&m, node)?;
            let t = placement::set_export(text, m.file(), s, *on);
            let label = if *on {
                format!("exported {node}")
            } else {
                format!("made {node} preview-only")
            };
            done(t, label)
        }
        Edit::Size { node, size } => {
            let s = out_stmt(&m, node)?;
            let t = placement::set_size(text, m.file(), s, *size);
            let label = match size {
                Some((w, h)) => format!("sized {node} {w}×{h}"),
                None => format!("{node} follows the bake size"),
            };
            done(t, label)
        }
        Edit::SetCode { node, code } => {
            let t = set_code(&m, node, code)?;
            done(t, format!("edited the code of {node}"))
        }
    }
}

/// `spec`'s statement, which must be an `out`: only outputs have export
/// settings (#152, #215).
fn out_stmt(m: &Model, spec: &str) -> Result<usize, String> {
    // `height` names the `out` when it shares its name (`out:height`).
    let s = match m.stmt(&format!("out:{spec}")) {
        Ok(s) if !spec.contains(':') => s,
        _ => m.stmt(spec)?,
    };
    match m.file().stmts.get(s).map(|st| st.kind) {
        Some(StmtKind::Out) => Ok(s),
        Some(k) => Err(format!(
            "`{spec}` is a {}: only an `out` is exported, with a size of its own",
            k.keyword()
        )),
        None => Err(format!("no node named `{spec}`")),
    }
}

/// The statement keywords: code that starts with one is a whole statement.
const KEYWORDS: &[&str] = &["let", "param", "out", "set", "block", "fn", "pass"];

/// `set-code`: replace node `spec`'s whole statement (its attributes kept),
/// or, given an expression, the value after its `=`. The new code must be
/// one statement; [`apply`] then checks that the file compiles.
fn set_code(m: &Model, spec: &str, code: &str) -> Result<String, String> {
    let i = m.find(spec)?;
    let n = &m.graph.nodes[i];
    if n.stmt.is_none() && n.broken.is_none() {
        return Err(format!(
            "`{spec}` is an input node: it has no code (wire into its consumer instead)"
        ));
    }
    let code = code.trim();
    if code.is_empty() {
        return Err("the code is empty (delete the node with `rm` instead)".into());
    }
    let first = code
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .next()
        .unwrap_or("");
    let whole = KEYWORDS.contains(&first);
    let stmt = match (n.broken.is_none(), n.stmt) {
        (true, Some(s)) => m.file().stmts.get(s),
        _ => None,
    };
    let range = match (whole, stmt) {
        (true, _) => n.span.range(),
        (false, None) => {
            return Err(format!(
                "`{spec}` does not parse: give its whole statement, from its keyword"
            ));
        }
        (false, Some(st)) => match st.kind {
            StmtKind::Block | StmtKind::Fn => {
                let kw = st.kind.keyword();
                return Err(format!(
                    "`{spec}` is a {kw}: give its whole item, from `{kw}` to its end"
                ));
            }
            _ => st.value.span.range(),
        },
    };
    let mut t = String::with_capacity(m.text.len() + code.len());
    t.push_str(&m.text[..range.start]);
    t.push_str(code);
    t.push_str(&m.text[range.end..]);
    let items = |f: &isoline_lang::ast::File| f.stmts.len() + f.errors.len();
    if items(&isoline_lang::parser::parse(&t).file) != items(m.file()) {
        return Err(if whole {
            format!("the new code of `{spec}` is not one statement")
        } else {
            format!("the new value of `{spec}` is not one expression")
        });
    }
    Ok(t)
}

/// `add`: a palette entry, or a quick expression (#87), with its own `uv`
/// node (#94), as the palette inserts it. The new text, the new node's name
/// and the label.
fn add(
    m: &Model,
    entry: &str,
    at: Option<(i64, i64)>,
    from: Option<&str>,
) -> Result<(String, String, String, String), String> {
    let g = &m.graph;
    let src = match from {
        Some(spec) => {
            let (node, out) = port_spec(spec);
            let i = m.find(node)?;
            let k = output(g, i, out)?;
            Some((i, k))
        }
        None => None,
    };
    let from = src.map(|(i, k)| palette::From {
        src: ports::source(&g.nodes, i, k),
        ty: g.nodes[i].outputs[k].ty,
    });
    let at = at.unwrap_or_else(|| default_at(m, src.map(|s| s.0)));
    let at = (placement::snap(at.0 as f32), placement::snap(at.1 as f32));
    let items = palette::items_for(m.file(), &m.text);
    let item = items
        .iter()
        .find(|it| it.name == entry)
        .or_else(|| items.iter().find(|it| it.name.eq_ignore_ascii_case(entry)));
    let mut note = from
        .as_ref()
        .map(|f| format!(" ← {}", f.src.text()))
        .unwrap_or_default();
    let mut warn = String::new();
    let (text, name) = match item {
        Some(it) => {
            let r = palette::insert(&m.text, m.file(), it.entry, at, from.as_ref())?;
            if let Some(p) = &r.into {
                note.push_str(&format!(" into {p}"));
            }
            if let Some(w) = r.warning {
                warn = format!(" · warning: {w}");
            }
            (r.text, r.name)
        }
        None if quick::is_expr(entry) => {
            let r = quick::insert(&m.text, m.file(), entry, at, from.as_ref())
                .map_err(|e| format!("can't add the expression: {e}"))?;
            (r.text, r.name)
        }
        None => {
            let mut msg = format!("no palette entry `{entry}`");
            let close = crate::cmd::nodes::similar(entry, items.iter().map(|it| it.name.as_str()));
            if !close.is_empty() {
                msg.push_str(&format!("; did you mean {}?", or_list(&close)));
            }
            return Err(msg);
        }
    };
    let text = instances::with_own(&text, &name);
    Ok((text, name.clone(), format!("added {name}{note}"), warn))
}

/// `` `a`, `b` or `c` ``.
pub fn or_list(names: &[String]) -> String {
    let q: Vec<String> = names.iter().map(|n| format!("`{n}`")).collect();
    match q.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} or {last}", rest.join(", ")),
        _ => q.join(""),
    }
}

/// Where `add` puts a node with no `--at`: right of its source, else right
/// of the whole graph, in free space ([`placement::free_spot`], #104).
fn default_at(m: &Model, from: Option<usize>) -> (i64, i64) {
    placement::free_spot(&m.graph.nodes, m.file(), from)
}

/// `wire SRC[.OUT] DST[.INPUT]`: into an input row (a block, call or
/// expression node), or onto a plain node's body (an `out`, a plain `let`),
/// as the canvas decides. `SRC` may be `uv`, `texel`, `pi` or `tau`: the consumer gets
/// its own node of it (#97).
fn wire(m: &Model, from: &str, to: &str) -> Result<(String, Step), String> {
    let g = &m.graph;
    let (dst, arg) = port_spec(to);
    let t = m.find(dst)?;
    let (src, out) = port_spec(from);
    if let Some(&(name, _)) = isoline_edit::graph::IMPLICIT
        .iter()
        .find(|(n, _)| *n == src)
    {
        let arg = arg.ok_or_else(|| format!("wire {name} into an input: {dst}.INPUT"))?;
        let k = input(g, t, arg)?;
        if !instances::takes_value(&g.nodes[t], k, name) {
            let ty = isoline_edit::graph::implicit_type(name).map_or("?", |t| t.name());
            return Err(format!(
                "{dst}.{arg} doesn't take a {name} node (not a {ty} input, or already wired)"
            ));
        }
        let w = Wire::Implicit {
            name,
            to: t,
            input: k,
        };
        let r = actions::wire(&m.text, &m.compiled, g, w, &Replaced::new())?;
        let owner = g.nodes[t].stmt.ok_or("no statement")?;
        let change = instances::Change::Set {
            owner,
            name: name.to_string(),
            at: instances::NEW_OFFSET,
        };
        let text = instances::apply(&r.done.text, std::slice::from_ref(&change));
        return Ok((text, step_of("wire", r.done)));
    }
    let f = m.find(src)?;
    let o = output(g, f, out)?;
    let w = match arg {
        Some(a) if g.nodes[t].has_rows() => Wire::Port {
            from: f,
            out: o,
            to: t,
            input: input(g, t, a)?,
        },
        Some(a) => {
            return Err(format!(
                "`{dst}` has no input rows: wire onto the node itself (`{dst}`, not `{dst}.{a}`)"
            ));
        }
        None => {
            actions::can_connect(&g.nodes, f, t)?;
            Wire::Connect {
                from: f,
                out: o,
                to: t,
            }
        }
    };
    let r = actions::wire(&m.text, &m.compiled, g, w, &Replaced::new())?;
    Ok((r.done.text.clone(), step_of("wire", r.done)))
}

/// `unwire DST[.INPUT] [--from SRC]`: remove the wire into that input (or
/// onto that plain node) as the canvas does (#56); `--from` picks one when
/// several arrive.
fn unwire(m: &Model, to: &str, from: Option<&str>) -> Result<(String, Step), String> {
    let g = &m.graph;
    let (dst, arg) = port_spec(to);
    let t = m.find(dst)?;
    let k = arg.map(|a| input(g, t, a)).transpose()?;
    let src = from
        .map(|s| {
            let (n, o) = port_spec(s);
            let i = m.find(n)?;
            Ok::<_, String>((i, o.map(|o| output(g, i, Some(o))).transpose()?))
        })
        .transpose()?;
    let edges: Vec<_> = g
        .edges
        .iter()
        .filter(|e| e.to == t && k.is_none_or(|k| e.input == k))
        .filter(|e| src.is_none_or(|(i, o)| e.from == i && o.is_none_or(|o| e.out == o)))
        .collect();
    let e = match edges.as_slice() {
        [one] => **one,
        [] => return Err(format!("nothing is wired into {to}")),
        many => {
            let names: Vec<String> = many
                .iter()
                .map(|e| display_name(&g.nodes[e.from]))
                .collect();
            return Err(format!(
                "{} wires arrive at {to} (from {}): pick one with --from",
                many.len(),
                names.join(", ")
            ));
        }
    };
    let w = actions::remove_wire(&g.nodes, &e);
    let r = actions::wire(&m.text, &m.compiled, g, w, &Replaced::new())?;
    Ok((r.done.text.clone(), step_of("unwire", r.done)))
}

fn step_of(op: &'static str, d: actions::Done) -> Step {
    Step {
        op,
        label: d.label,
        note: d.note,
    }
}

/// `value` for input `p` as its inline widget would write it (#12, #86):
/// numbers, `vec2(x, y)` / `x, y` and colours checked against the input's
/// kind; anything else (an enum choice, a path, an expression) as written.
fn typed_value(p: &isoline_edit::graph::Port, value: &str) -> Result<String, String> {
    let current = match &p.binding {
        Binding::Expr(t) | Binding::Default(t) => literal::parse(t, p.ty),
        _ => None,
    };
    let like = current.or(match p.ty {
        Some(isoline_core::Type::Int) => Some(Lit::Int(0)),
        Some(isoline_core::Type::Float) => Some(Lit::Float(0.0)),
        Some(isoline_core::Type::Vec2) => Some(Lit::vector(&[0.0; 2])),
        Some(isoline_core::Type::Vec3) => Some(Lit::vector(&[0.0; 3])),
        Some(isoline_core::Type::Vec4) if Hex::parse(value.trim()).is_none() => {
            Some(Lit::vector(&[0.0; 4]))
        }
        Some(isoline_core::Type::Color) if Hex::parse(value.trim()).is_some() => {
            Some(Lit::Color(Hex::default()))
        }
        _ => None,
    });
    match like {
        Some(l) => literal::checked(value, l).or_else(|e| as_expression(value).ok_or(e)),
        None => Ok(value.trim().to_string()),
    }
}

/// `value` as an expression for an input (#140): not a literal but a name,
/// a call or arithmetic (`k`, `fbm(uv)`, `uv.x * 4`), parenthesised unless
/// it is one term. `None` for text meant as a literal (a number, a colour,
/// `x, y`), so the literal's own error stands. The compile check after the
/// edit decides whether the expression is valid.
fn as_expression(value: &str) -> Option<String> {
    let t = value.trim();
    let c0 = t.chars().next()?;
    if !(c0.is_alphabetic() || c0 == '_' || c0 == '(' || c0 == '-')
        || t.parse::<f64>().is_ok()
        || t.starts_with('#')
    {
        return None;
    }
    // A comma at the top level is a loose `x, y`, not one expression; and
    // note whether the text is one call `f(…)` (its first `(` closing at
    // the very end).
    let mut depth = 0i32;
    let mut first_close = None;
    for (k, c) in t.char_indices() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => {
                depth -= 1;
                if depth == 0 && first_close.is_none() {
                    first_close = Some(k);
                }
            }
            ',' if depth == 0 => return None,
            _ => {}
        }
    }
    let name = |s: &str| {
        s.chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '.')
    };
    let call = c0 != '(' && first_close == Some(t.len() - 1) && {
        let open = t.find('(').unwrap_or(0);
        name(&t[..open])
    };
    Some(if name(t) || call {
        t.to_string()
    } else {
        format!("({t})")
    })
}

/// The result of [`apply`].
#[derive(Clone, Debug)]
pub struct Applied {
    pub text: String,
    pub steps: Vec<Step>,
    /// Statements added (by name), and statements whose text changed or
    /// went away.
    pub new: Vec<String>,
    pub changed: Vec<String>,
    pub removed: Vec<String>,
}

/// Why [`apply`] refused: the edit that failed (its index and op), and the
/// reason; or the result's new errors.
#[derive(Clone, Debug)]
pub enum Refused {
    Edit {
        index: usize,
        op: &'static str,
        message: String,
    },
    Errors {
        text: String,
    },
}

/// Apply `edits` in order to `text`, all or nothing. The result is
/// formatted when `text` was, and must compile with no more errors than
/// `text` had.
pub fn apply(text: &str, path: Option<&Path>, edits: &[Edit]) -> Result<Applied, Refused> {
    let mut cur = text.to_string();
    let mut steps = Vec::new();
    for (index, e) in edits.iter().enumerate() {
        let (t, s) = apply_one(&cur, path, e).map_err(|message| Refused::Edit {
            index,
            op: e.op(),
            message,
        })?;
        cur = t;
        steps.push(s);
    }
    let was_clean = isoline_lang::fmt::format(text).is_ok_and(|f| f == text);
    if was_clean && let Ok(f) = isoline_lang::fmt::format(&cur) {
        cur = f;
    }
    let before = compile(text, path)
        .diagnostics
        .iter()
        .filter(|d| d.is_error())
        .count();
    let after = compile(&cur, path)
        .diagnostics
        .iter()
        .filter(|d| d.is_error())
        .count();
    if after > before {
        return Err(Refused::Errors { text: cur });
    }
    let (new, changed, removed) = changes(text, &cur);
    Ok(Applied {
        text: cur,
        steps,
        new,
        changed,
        removed,
    })
}

/// Statement names (`out:NAME` for an `out`) added, changed and removed
/// from `old` to `new`, each list sorted.
fn changes(old: &str, new: &str) -> (Vec<String>, Vec<String>, Vec<String>) {
    let stmts = |t: &str| -> Vec<(String, String)> {
        let f = isoline_lang::parser::parse(t).file;
        f.stmts
            .iter()
            .map(|s| {
                let key = match s.kind {
                    StmtKind::Out => format!("out:{}", s.name.name),
                    StmtKind::Set => format!("set:{}", s.name.name),
                    _ => s.name.name.clone(),
                };
                let r = s.full_span().range();
                (key, t.get(r).unwrap_or("").to_string())
            })
            .collect()
    };
    let (a, b) = (stmts(old), stmts(new));
    let find =
        |v: &[(String, String)], k: &str| v.iter().find(|(n, _)| n == k).map(|x| x.1.clone());
    let mut added: Vec<String> = b
        .iter()
        .filter(|(k, _)| find(&a, k).is_none())
        .map(|(k, _)| k.clone())
        .collect();
    let mut changed: Vec<String> = b
        .iter()
        .filter(|(k, t)| find(&a, k).is_some_and(|o| o != *t))
        .map(|(k, _)| k.clone())
        .collect();
    let mut removed: Vec<String> = a
        .iter()
        .filter(|(k, _)| find(&b, k).is_none())
        .map(|(k, _)| k.clone())
        .collect();
    for v in [&mut added, &mut changed, &mut removed] {
        v.sort();
        v.dedup();
    }
    (added, changed, removed)
}

/// A result as JSON (`"schema": 1`).
pub fn applied_json(a: &Applied, path: &str, written: bool, diff: Option<&str>) -> Value {
    let mut v = json!({
        "schema": super::query::SCHEMA,
        "ok": true,
        "file": path,
        "written": written,
        "edits": a.steps.iter().map(|s| json!({
            "op": s.op, "label": s.label, "note": s.note.trim_start_matches(" · ").trim(),
        })).collect::<Vec<_>>(),
        "new": a.new,
        "changed": a.changed,
        "removed": a.removed,
    });
    if let Some(d) = diff {
        v["diff"] = json!(d);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_round_trip_through_json() {
        let all = [
            Edit::Add {
                entry: "fbm".into(),
                name: Some("n".into()),
                at: Some((20, -40)),
                from: Some("a.h".into()),
            },
            Edit::Add {
                entry: "(_ + 7) / 4".into(),
                name: None,
                at: None,
                from: None,
            },
            Edit::Rm(vec!["a".into(), "uv@b".into()]),
            Edit::Rename {
                node: "a".into(),
                to: "b".into(),
            },
            Edit::Mv {
                node: "a".into(),
                at: (0, 20),
            },
            Edit::Wire {
                from: "a".into(),
                to: "b.x".into(),
            },
            Edit::Unwire {
                to: "b.x".into(),
                from: Some("a".into()),
            },
            Edit::Set {
                to: "b.x".into(),
                value: "0.5".into(),
            },
            Edit::Dup("a".into()),
            Edit::Promote("a".into()),
            Edit::Inline("a".into()),
            Edit::Materialise("a".into()),
            Edit::Dematerialise("a".into()),
            Edit::Collapse {
                node: "a".into(),
                on: false,
            },
            Edit::Preview {
                node: "a".into(),
                output: Some("m".into()),
                on: true,
            },
            Edit::SetCode {
                node: "a".into(),
                code: "uv.x * 2".into(),
            },
        ];
        for e in all {
            assert_eq!(
                Edit::from_json(&e.to_json()).as_ref(),
                Ok(&e),
                "{}",
                e.to_json()
            );
        }
    }

    #[test]
    fn edits_take_aliases_and_list_their_fields() {
        let e = Edit::from_json(&json!({"op": "wire", "src": "a", "dst": "b.x"})).unwrap();
        assert_eq!(
            e,
            Edit::Wire {
                from: "a".into(),
                to: "b.x".into()
            }
        );
        let e = Edit::from_json(&json!({"op": "rename", "name": "a", "new": "b"})).unwrap();
        assert_eq!(
            e,
            Edit::Rename {
                node: "a".into(),
                to: "b".into()
            }
        );
        let e = Edit::from_json(&json!({"op": "set_code", "node": "a", "code": "1"})).unwrap();
        assert_eq!(e.op(), "set-code");
        let err = Edit::from_json(&json!({"op": "set", "node": "a", "value": 1})).unwrap_err();
        assert!(err.contains("takes no field \"node\""), "{err}");
        assert!(err.contains("to, value"), "{err}");
        let err = Edit::from_json(&json!({"op": "wyre"})).unwrap_err();
        assert!(err.contains("did you mean `wire`"), "{err}");
        let err = Edit::from_json(&json!({"op": "set", "dst": "a.x", "to": "a.x", "value": 1}))
            .unwrap_err();
        assert!(err.contains("twice"), "{err}");
    }

    #[test]
    fn values_can_be_expressions() {
        assert_eq!(as_expression("k").as_deref(), Some("k"));
        assert_eq!(as_expression("uv.x * 4").as_deref(), Some("(uv.x * 4)"));
        assert_eq!(as_expression("fbm(uv)").as_deref(), Some("fbm(uv)"));
        assert_eq!(
            as_expression("fbm(uv) * f(2)").as_deref(),
            Some("(fbm(uv) * f(2))")
        );
        assert_eq!(as_expression("(a) * (b)").as_deref(), Some("((a) * (b))"));
        assert_eq!(as_expression("0.5"), None);
        assert_eq!(as_expression("-2"), None);
        assert_eq!(as_expression("#ff0000"), None);
        assert_eq!(as_expression("0.5, 0.5"), None);
        assert_eq!(as_expression("a, b"), None);
    }

    const SRC: &str = "param k = 2\nlet a = uv.x * k\nout h = a\n";

    fn refused_code(r: Result<Applied, Refused>) -> &'static str {
        match r {
            Err(Refused::Edit { message, .. }) => refusal_code(&message),
            Err(Refused::Errors { .. }) => "errors",
            Ok(a) => panic!("applied: {}", a.text),
        }
    }

    #[test]
    fn set_code_replaces_an_expression_or_a_statement() {
        let one = |node: &str, code: &str| {
            apply(
                SRC,
                None,
                &[Edit::SetCode {
                    node: node.into(),
                    code: code.into(),
                }],
            )
        };
        let a = one("a", "uv.y * k + 0.5").unwrap();
        assert!(a.text.contains("let a = uv.y * k + 0.5"), "{}", a.text);
        assert_eq!(a.changed, ["a"]);
        let a = one("a", "let a = fbm(uv, freq=k)").unwrap();
        assert!(a.text.contains("let a = fbm(uv, freq=k)"), "{}", a.text);
        let a = one("out:h", "a * 0.5").unwrap();
        assert!(a.text.contains("out h = a * 0.5"), "{}", a.text);
        // Checked: it compiles, is one statement, names a real node.
        assert_eq!(refused_code(one("a", "nothing_here * 2")), "errors");
        assert_eq!(refused_code(one("a", "let a = 1\nlet b = 2")), "refused");
        assert_eq!(refused_code(one("zz", "1")), "not_found");
    }

    #[test]
    fn set_takes_an_expression() {
        let src = "param k = 2\nlet n = fbm(uv, freq=4)\nout h = n\n";
        let set = |to: &str, value: &str| {
            apply(
                src,
                None,
                &[Edit::Set {
                    to: to.into(),
                    value: value.into(),
                }],
            )
        };
        let a = set("n.freq", "k * 8").unwrap();
        assert!(a.text.contains("k * 8"), "{}", a.text);
        assert_eq!(refused_code(set("n.freq", "nothing_here")), "errors");
        assert_eq!(refused_code(set("n.nope", "1")), "not_found");
        assert_eq!(refused_code(set("zz.freq", "1")), "not_found");
    }
}
