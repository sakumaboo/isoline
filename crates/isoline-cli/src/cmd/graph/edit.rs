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
        }
    }

    /// An entry of a `graph apply` file: an object with `"op"` and the
    /// subcommand's arguments by name (docs/reference/session-protocol.md).
    pub fn from_json(v: &Value) -> Result<Edit, String> {
        let op = v
            .get("op")
            .and_then(Value::as_str)
            .ok_or("every edit needs an \"op\"")?;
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
            let (t, new, label) = add(&m, entry, *at, from.as_deref())?;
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
            Ok((r?, step(label, format!(" = {lit}"))))
        }
        Edit::Dup(node) => {
            let s = m.stmt(node)?;
            let d = refactor::duplicate(text, m.file(), &[(s, None)])?;
            let note = format!(" as {}", d.names.join(", "));
            Ok((d.text, step(format!("duplicated {node}"), note)))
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
    }
}

/// `add`: a palette entry, or a quick expression (#87), with its own `uv`
/// node (#94), as the palette inserts it. The new text, the new node's name
/// and the label.
fn add(
    m: &Model,
    entry: &str,
    at: Option<(i64, i64)>,
    from: Option<&str>,
) -> Result<(String, String, String), String> {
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
    let note = from
        .as_ref()
        .map(|f| format!(" ← {}", f.src.text()))
        .unwrap_or_default();
    let (text, name) = match item {
        Some(it) => {
            let r = palette::insert(&m.text, m.file(), it.entry, at, from.as_ref())?;
            (r.text, r.name)
        }
        None if quick::is_expr(entry) => {
            let r = quick::insert(&m.text, m.file(), entry, at, from.as_ref())
                .map_err(|e| format!("can't add the expression: {e}"))?;
            (r.text, r.name)
        }
        None => {
            let mut msg = format!("no palette entry `{entry}`");
            if let Some(s) =
                isoline_lang::diag::suggest(entry, items.iter().map(|it| it.name.as_str()))
            {
                msg.push_str(&format!("; did you mean `{s}`?"));
            }
            return Err(msg);
        }
    };
    let text = instances::with_own(&text, &name);
    Ok((text, name.clone(), format!("added {name}{note}")))
}

/// Where `add` puts a node with no `--at`: right of its source, else right
/// of the whole graph, in free space ([`placement::free_spot`], #104).
fn default_at(m: &Model, from: Option<usize>) -> (i64, i64) {
    placement::free_spot(&m.graph.nodes, m.file(), from)
}

/// `wire SRC[.OUT] DST[.INPUT]`: into an input row (a block, call or
/// expression node), or onto a plain node's body (an `out`, a plain `let`),
/// as the canvas decides. `SRC` may be `uv` or `texel`: the consumer gets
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
        if !instances::takes_implicit(&g.nodes[t], k) {
            return Err(format!(
                "{dst}.{arg} doesn't take a {name} node (not a vec2 input, or already wired)"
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
        Some(isoline_core::Type::Vec2) => Some(Lit::Vec2([0.0, 0.0])),
        Some(isoline_core::Type::Color) if Hex::parse(value.trim()).is_some() => {
            Some(Lit::Color(Hex::default()))
        }
        _ => None,
    });
    match like {
        Some(l) => literal::checked(value, l),
        None => Ok(value.trim().to_string()),
    }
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
}
