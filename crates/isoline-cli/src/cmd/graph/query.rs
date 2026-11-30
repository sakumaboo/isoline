//! `isoline graph show | node | deps | users | doc`: the graph as the
//! editor's canvas shows it, as text or JSON (`"schema": 1`,
//! docs/reference/session-protocol.md).

use std::collections::VecDeque;

use isoline_edit::graph::{self, Binding, Form, Graph, Node};
use isoline_edit::{help, placement};
use isoline_lang::diag::LineIndex;
use serde_json::{Value, json};

use super::model::{Model, display_name, kind_name};

/// The JSON schema version of every `isoline graph` result.
pub const SCHEMA: u32 = 1;

/// A coordinate: an integer when it is one.
fn num(v: f64) -> Value {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        Value::from(v as i64)
    } else {
        Value::from(v)
    }
}

fn ty(t: Option<isoline_core::Type>) -> Value {
    t.map_or(Value::Null, |t| Value::from(t.name()))
}

/// The nodes shown: every node but transient ones (which have no text).
fn shown(g: &Graph) -> impl Iterator<Item = (usize, &Node)> {
    g.nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| n.transient.is_none())
}

/// The sources wired into input `k` of node `i`, as `NODE` or `NODE.OUT`.
fn sources(g: &Graph, i: usize, k: usize) -> Vec<String> {
    g.edges
        .iter()
        .filter(|e| e.to == i && e.input == k)
        .map(|e| {
            let s = &g.nodes[e.from];
            match s.outputs.get(e.out) {
                Some(o) if s.is_block() => format!("{}.{}", display_name(s), o.name),
                _ => display_name(s),
            }
        })
        .collect()
}

fn binding(g: &Graph, i: usize, k: usize) -> Value {
    let from = sources(g, i, k);
    match &g.nodes[i].inputs[k].binding {
        Binding::Wire => json!({ "kind": "wire", "from": from }),
        Binding::Expr(t) => json!({ "kind": "value", "text": t, "from": from }),
        Binding::Default(t) => json!({ "kind": "default", "text": t }),
        Binding::Chip(t) => json!({ "kind": "expr", "text": t, "from": from }),
        Binding::Placeholder(t) => json!({ "kind": "placeholder", "text": t }),
        Binding::None if from.is_empty() => json!({ "kind": "none" }),
        Binding::None => json!({ "kind": "wire", "from": from }),
    }
}

fn form(n: &Node) -> &'static str {
    match n.form {
        Form::Compact => "compact",
        Form::Block => "block",
        Form::Call { .. } => "call",
        Form::Expr(_) => "expr",
    }
}

/// A node's `#[preview]`: `true`, the output it names, or `null`.
fn preview(m: &Model, n: &Node) -> Value {
    let Some(s) = n.stmt.and_then(|s| m.file().stmts.get(s)) else {
        return Value::Null;
    };
    match s.attrs.iter().rev().find(|a| a.name.name == "preview") {
        None => Value::Null,
        Some(a) => match a.args.as_slice() {
            [isoline_lang::ast::AttrArg::Expr(e)] => m
                .text
                .get(e.span.range())
                .map_or(Value::Bool(true), |t| Value::from(t.trim())),
            _ => Value::Bool(true),
        },
    }
}

/// One node as JSON: what `graph show` lists for every node.
pub fn node_json(m: &Model, i: usize) -> Value {
    let g = &m.graph;
    let n = &g.nodes[i];
    let stmt = n.stmt.and_then(|s| m.file().stmts.get(s));
    let pos = stmt
        .and_then(placement::read_pos)
        .map_or(Value::Null, |(x, y)| json!([num(x), num(y)]));
    let inputs: Vec<Value> = n
        .inputs
        .iter()
        .enumerate()
        .map(|(k, p)| {
            let mut v = json!({
                "name": p.name,
                "type": ty(p.ty),
                "binding": binding(g, i, k),
            });
            if !p.options.is_empty() {
                v["options"] = json!(p.options);
            }
            if let Some(exts) = p.path {
                v["path"] = json!({ "extensions": exts, "missing": p.missing });
            }
            v
        })
        .collect();
    let outputs: Vec<Value> = n
        .outputs
        .iter()
        .map(|p| json!({ "name": p.name, "type": ty(p.ty) }))
        .collect();
    let mut v = json!({
        "name": display_name(n),
        "kind": kind_name(n),
        "subtitle": graph::subtitle(n),
        "form": form(n),
        "pos": pos,
        "collapsed": n.collapsed,
        "preview": preview(m, n),
        "inputs": inputs,
        "outputs": outputs,
        "error": n.error,
    });
    if !n.op.is_empty() {
        v["op"] = json!(n.op);
    }
    if let Some(d) = &n.doc {
        v["doc"] = json!(d);
    }
    if let Some(c) = n.tint {
        v["color"] = json!(format!("#{:02x}{:02x}{:02x}{:02x}", c[0], c[1], c[2], c[3]));
    }
    if let Some(inst) = &n.instance {
        v["instance"] = json!({
            "of": n.name,
            "consumer": inst.owner_name,
            "offset": [inst.offset.x, inst.offset.y],
            "written": !inst.auto,
        });
    }
    if let Some(b) = &n.broken {
        v["broken"] = json!({ "text": b.text, "message": b.message });
    }
    v
}

fn wires_json(g: &Graph) -> Vec<Value> {
    g.edges
        .iter()
        .map(|e| {
            let (s, t) = (&g.nodes[e.from], &g.nodes[e.to]);
            json!({
                "from": display_name(s),
                "output": s.outputs.get(e.out).map(|p| p.name.as_str()),
                "to": display_name(t),
                "input": t.inputs.get(e.input).map(|p| p.name.as_str()),
                "secondary": graph::secondary(&g.nodes, e),
            })
        })
        .collect()
}

pub fn diagnostics_json(m: &Model, path: &str) -> Vec<Value> {
    m.compiled
        .diagnostics
        .iter()
        .map(|d| crate::term::diagnostic_json(d, path, &m.text))
        .collect()
}

/// `graph show`: every node, wire and diagnostic.
pub fn show_json(m: &Model, path: &str) -> Value {
    json!({
        "schema": SCHEMA,
        "file": path,
        "nodes": shown(&m.graph).map(|(i, _)| node_json(m, i)).collect::<Vec<_>>(),
        "wires": wires_json(&m.graph),
        "fns": m.graph.fns.iter().map(|(n, _)| n).collect::<Vec<_>>(),
        "diagnostics": diagnostics_json(m, path),
    })
}

/// A node's one-line summary: `name  kind · subtitle  (x, y)`.
fn line(m: &Model, i: usize) -> String {
    let n = &m.graph.nodes[i];
    let mut s = format!("{:<16} {}", display_name(n), kind_name(n));
    let sub = graph::subtitle(n);
    let sub = sub.strip_prefix(kind_name(n)).unwrap_or(&sub).trim();
    if !sub.is_empty() {
        s.push_str(&format!(" · {sub}"));
    }
    if let Some((x, y)) = n
        .stmt
        .and_then(|s| m.file().stmts.get(s))
        .and_then(placement::read_pos)
    {
        s.push_str(&format!("  @({}, {})", num(x), num(y)));
    }
    let mut flags = Vec::new();
    if n.collapsed {
        flags.push("collapsed".to_string());
    }
    match preview(m, n) {
        Value::Bool(true) => flags.push("preview".into()),
        Value::String(o) => flags.push(format!("preview {o}")),
        _ => {}
    }
    if n.error {
        flags.push("error".into());
    }
    if !flags.is_empty() {
        s.push_str(&format!("  [{}]", flags.join(", ")));
    }
    s
}

/// A node's ports, one per line, indented.
fn ports(m: &Model, i: usize) -> Vec<String> {
    let g = &m.graph;
    let n = &g.nodes[i];
    let t = |p: &graph::Port| p.ty.map_or("?", |t| t.name());
    let mut out = Vec::new();
    for (k, p) in n.inputs.iter().enumerate() {
        let from = sources(g, i, k);
        let what = match &p.binding {
            Binding::Wire => format!("← {}", from.join(", ")),
            Binding::Expr(t) if from.is_empty() => format!("= {t}"),
            Binding::Expr(t) | Binding::Chip(t) => format!("= {t}  ← {}", from.join(", ")),
            Binding::Default(t) => format!("= {t}  (default)"),
            Binding::Placeholder(t) => format!("(unconnected: placeholder {t})"),
            Binding::None if from.is_empty() => "(unconnected)".into(),
            Binding::None => format!("← {}", from.join(", ")),
        };
        out.push(format!("    in  {}: {}  {what}", p.name, t(p)));
    }
    for p in &n.outputs {
        out.push(format!("    out {}: {}", p.name, t(p)));
    }
    out
}

pub fn show_text(m: &Model) -> String {
    let mut s = String::new();
    for (i, _) in shown(&m.graph) {
        s.push_str(&line(m, i));
        s.push('\n');
        for p in ports(m, i) {
            s.push_str(&p);
            s.push('\n');
        }
    }
    if !m.graph.fns.is_empty() {
        let names: Vec<&str> = m.graph.fns.iter().map(|(n, _)| n.as_str()).collect();
        s.push_str(&format!("fns: {}\n", names.join(", ")));
    }
    s
}

/// `graph node`: one node in full, with its code and span.
pub fn node_full_json(m: &Model, i: usize, path: &str) -> Value {
    let n = &m.graph.nodes[i];
    let mut v = node_json(m, i);
    v["schema"] = json!(SCHEMA);
    v["file"] = json!(path);
    if n.stmt.is_some() || n.broken.is_some() {
        let idx = LineIndex::new(&m.text);
        let (start, end) = (n.span.start as usize, n.span.end as usize);
        let (line, col) = idx.line_col(start);
        let (end_line, end_col) = idx.line_col(end);
        v["code"] = json!(m.text.get(start..end).unwrap_or(""));
        v["span"] = json!({
            "byte_start": start, "byte_end": end,
            "line": line, "column": col, "end_line": end_line, "end_column": end_col,
        });
    }
    v["help"] = json!(help::node(&m.graph, i, m.file(), &m.text));
    v["deps"] = json!(neighbours(&m.graph, i, true));
    v["users"] = json!(neighbours(&m.graph, i, false));
    v
}

pub fn node_text(m: &Model, i: usize) -> String {
    let n = &m.graph.nodes[i];
    let mut s = line(m, i);
    s.push('\n');
    for p in ports(m, i) {
        s.push_str(&p);
        s.push('\n');
    }
    if let Some(code) = m.text.get(n.span.start as usize..n.span.end as usize)
        && (n.stmt.is_some() || n.broken.is_some())
    {
        let (line, _) = LineIndex::new(&m.text).line_col(n.span.start as usize);
        s.push_str(&format!("--- line {line}\n{code}\n"));
    }
    s
}

/// The nodes wired into node `i` (`up`) or out of it, each once, by name.
fn neighbours(g: &Graph, i: usize, up: bool) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for e in &g.edges {
        let other = match up {
            true if e.to == i => e.from,
            false if e.from == i => e.to,
            _ => continue,
        };
        let name = display_name(&g.nodes[other]);
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// The nodes upstream (`up`) or downstream of node `i`, breadth first, with
/// their distance; at most `depth` steps away (`None`: all).
pub fn traverse(g: &Graph, i: usize, up: bool, depth: Option<usize>) -> Vec<(usize, usize)> {
    let mut seen = vec![false; g.nodes.len()];
    seen[i] = true;
    let mut queue = VecDeque::from([(i, 0)]);
    let mut out = Vec::new();
    while let Some((n, d)) = queue.pop_front() {
        if depth.is_some_and(|max| d >= max) {
            continue;
        }
        for e in &g.edges {
            let next = match up {
                true if e.to == n => e.from,
                false if e.from == n => e.to,
                _ => continue,
            };
            if !seen[next] {
                seen[next] = true;
                out.push((next, d + 1));
                queue.push_back((next, d + 1));
            }
        }
    }
    out
}

pub fn traverse_json(m: &Model, i: usize, up: bool, depth: Option<usize>, path: &str) -> Value {
    let g = &m.graph;
    let list: Vec<Value> = traverse(g, i, up, depth)
        .into_iter()
        .map(|(n, d)| {
            json!({
                "name": display_name(&g.nodes[n]),
                "kind": kind_name(&g.nodes[n]),
                "depth": d,
            })
        })
        .collect();
    json!({
        "schema": SCHEMA,
        "file": path,
        "node": display_name(&g.nodes[i]),
        "direction": if up { "deps" } else { "users" },
        "depth": depth,
        "nodes": list,
    })
}

pub fn traverse_text(m: &Model, i: usize, up: bool, depth: Option<usize>) -> String {
    let g = &m.graph;
    traverse(g, i, up, depth)
        .into_iter()
        .map(|(n, d)| {
            format!(
                "{}{} {}\n",
                "  ".repeat(d - 1),
                display_name(&g.nodes[n]),
                kind_name(&g.nodes[n])
            )
        })
        .collect()
}

/// `graph doc NAME`: the help text the editor shows for a node of the file,
/// a `fn` of it, a builtin or an implicit value, in that order, and what it
/// was found as.
pub fn doc(m: &Model, name: &str) -> Option<(&'static str, String)> {
    if let Ok(i) = m.find(name)
        && let Some(t) = help::node(&m.graph, i, m.file(), &m.text)
    {
        return Some(("node", t));
    }
    if let Some(t) = help::user_fn(m.file(), &m.text, name) {
        return Some(("fn", t));
    }
    if let Some(t) = help::builtin(name) {
        return Some(("builtin", t));
    }
    help::implicit(name).map(|t| ("implicit", t))
}
