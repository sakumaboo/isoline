//! The graph view model, derived from a compile (docs/DESIGN.md §5.7, §14.3).
//!
//! Node kinds:
//!
//! - **block**: one input port per declared input and one output port per
//!   declared output, typed by the checker ([`isoline_lang::BlockInfo`]);
//! - **plain `let`**: a compact expression node with one output; every name it
//!   references feeds its single input;
//! - **`param`**: a source, one output (and an input if it references other
//!   params);
//! - **`out`**: a sink, one input;
//! - **implicit values** (`uv`, `texel`): sources, added when referenced.
//!
//! Edges come from block input bindings that are wires (`d = shape`,
//! `h = terrain.height`), each to the exact output port it names, and from
//! name references in plain statements. Nodes are laid out in layers by
//! dependency depth.
//!
//! When the text has a parse error the parser recovers per statement (#49):
//! every statement that parsed is a node as usual, and each broken one is an
//! **error node** ([`Broken`]) showing its text and diagnostic, which can be
//! moved, deleted and opened in the node editor. Only when recovery fails is
//! the last good graph kept instead ([`Graph::sync`]).

use std::collections::HashMap;

use isoline_core::Type;
use isoline_lang::ast::{CallStyle, ErrorItem, Expr, ExprKind, File, Stmt, StmtKind};
use isoline_lang::{BlockInfo, Compiled, Span};

use crate::widgets;

/// Implicit values shown as source nodes when referenced.
pub const IMPLICIT: [(&str, Type); 2] = [("uv", Type::Vec2), ("texel", Type::Vec2)];

/// What feeds an input port.
#[derive(Clone, Debug, PartialEq)]
pub enum Binding {
    /// An edge arrives here.
    Wire,
    /// A literal or an expression, with its source text (no edge).
    Expr(String),
    /// Nothing: an unconnected block input (E0220), or a plain node's input.
    None,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Port {
    pub name: String,
    /// The checker's type; `None` when it is not known.
    pub ty: Option<Type>,
    pub binding: Binding,
}

impl Port {
    fn new(name: impl Into<String>, ty: Option<Type>) -> Port {
        Port {
            name: name.into(),
            ty,
            binding: Binding::None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub name: String,
    /// `None` for an implicit value (`uv`, `texel`).
    pub kind: Option<StmtKind>,
    /// Statement index in the file; for an error node, `file.stmts.len()`
    /// plus its index in `file.errors` (see [`item`]).
    pub stmt: Option<usize>,
    /// The statement, from its keyword to its end (a block's closing `}`).
    pub span: Span,
    /// What the node computes, e.g. `fbm` or `*` (empty for blocks).
    pub op: String,
    pub inputs: Vec<Port>,
    pub outputs: Vec<Port>,
    /// Source nodes, each once, in first-reference order.
    pub deps: Vec<usize>,
    pub layer: usize,
    pub row: usize,
    /// An error diagnostic lies inside [`Node::span`].
    pub error: bool,
    /// The statement has `#[collapsed]`: drawn as its header only (#17).
    pub collapsed: bool,
    /// An error node: a statement that failed to parse (#49). Its `kind` is
    /// `None` and it has no input ports, widgets or swatches.
    pub broken: Option<Broken>,
    /// Colour literals shown in the node's swatch strip (#50).
    pub swatches: Vec<Swatch>,
    /// The statement's `#[doc("…")]` text (#40).
    pub doc: Option<String>,
    /// The statement's `#[color(#…)]`, which tints the node (#40).
    pub tint: Option<[u8; 4]>,
}

/// A colour literal in a node's statement, edited by a swatch on the node.
#[derive(Clone, Debug, PartialEq)]
pub struct Swatch {
    pub span: Span,
    pub hex: widgets::Hex,
}

impl Node {
    pub fn is_block(&self) -> bool {
        self.kind == Some(StmtKind::Block)
    }
}

/// The text of `s`'s `#[doc("…")]` (the last one, as for every attribute
/// given twice), if it is well-formed.
pub fn doc_attr(s: &Stmt) -> Option<String> {
    match s
        .attrs
        .iter()
        .rev()
        .find(|a| a.name.name == "doc")?
        .args
        .as_slice()
    {
        [isoline_lang::ast::AttrArg::Str(t, _)] => Some(t.clone()),
        _ => None,
    }
}

/// The colour of `s`'s `#[color(#…)]` (the last one), if it is well-formed;
/// `src` is the text `s` was parsed from.
pub fn color_attr(src: &str, s: &Stmt) -> Option<[u8; 4]> {
    match s
        .attrs
        .iter()
        .rev()
        .find(|a| a.name.name == "color")?
        .args
        .as_slice()
    {
        [isoline_lang::ast::AttrArg::Expr(e)] if matches!(e.kind, ExprKind::Color(_)) => {
            Some(widgets::Hex::parse(src.get(e.span.range())?)?.rgba)
        }
        _ => None,
    }
}

/// What an error node shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Broken {
    /// The statement's keyword, if it starts with one.
    pub kind: Option<StmtKind>,
    /// Its source text after any attributes that parsed, trimmed.
    pub text: String,
    /// The first error diagnostic inside it.
    pub message: String,
}

/// What a node's statement index refers to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Item<'a> {
    Stmt(&'a Stmt),
    Error(&'a ErrorItem),
}

/// The statement or error item at node statement index `i` in `file` (see
/// [`Node::stmt`]).
pub fn item(file: &File, i: usize) -> Option<Item<'_>> {
    match file.stmts.get(i) {
        Some(s) => Some(Item::Stmt(s)),
        None => file.errors.get(i - file.stmts.len()).map(Item::Error),
    }
}

/// What an error node shows under it: the first line of its text and its
/// diagnostic, each cut to 40 characters.
pub fn broken_subtitle(b: &Broken) -> String {
    let cut = |s: &str| {
        if s.chars().count() <= 40 {
            s.to_string()
        } else {
            format!("{}…", s.chars().take(39).collect::<String>())
        }
    };
    let first = b.text.lines().next().unwrap_or("");
    let line = if b.text.contains('\n') {
        cut(&format!("{} …", first.trim_end()))
    } else {
        cut(first)
    };
    format!("{line}\n✗ {}", cut(&b.message))
}

/// The name an error node shows: the statement's name, or `?` when the
/// parser never got that far.
pub fn broken_name(e: &ErrorItem) -> String {
    e.name
        .as_ref()
        .map_or_else(|| "?".into(), |n| n.name.clone())
}

/// From output port `out` of node `from` to input port `input` of node `to`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Edge {
    pub from: usize,
    pub out: usize,
    pub to: usize,
    pub input: usize,
}

/// Whether wire `e` is *secondary* (#42, docs/DESIGN.md §14.1): it does not
/// carry an image-varying field, because its source is a param (a constant)
/// or an implicit value (`uv`, `texel`). Secondary wires are drawn dashed
/// and dimmer; every other wire, `.at()` lookups included, is solid.
pub fn secondary(nodes: &[Node], e: &Edge) -> bool {
    nodes
        .get(e.from)
        .is_some_and(|n| n.kind == Some(StmtKind::Param) || (n.kind.is_none() && n.stmt.is_none()))
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Graph {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    /// The text has a parse error the parser could not recover from; this is
    /// the last graph that parsed (or recovered), so its statement indices may
    /// not match the current file.
    pub stale: bool,
    /// The text has a parse error and the graph was built from the
    /// statements recovered around it: nodes can be moved, deleted, renamed
    /// and edited, but not wired or added.
    pub recovered: bool,
    /// The file's `fn`s (#68), which are not nodes: name and statement index.
    pub fns: Vec<(String, usize)>,
    /// `(node, fn)`: node `node` calls `fns[fn]`, in its value, a block's
    /// bindings or its body.
    pub calls: Vec<(usize, usize)>,
}

/// The `fn`s node `i` calls: name and statement index, in order of first
/// call (for "go to fn" in its menu).
pub fn called_fns(g: &Graph, i: usize) -> Vec<(&str, usize)> {
    g.calls
        .iter()
        .filter(|(n, _)| *n == i)
        .filter_map(|&(_, f)| g.fns.get(f).map(|(name, s)| (name.as_str(), *s)))
        .collect()
}

/// The indices into `fns` of the `fn`s that statement `s` calls.
fn fn_calls(s: &Stmt, fns: &[(String, usize)]) -> Vec<usize> {
    let mut exprs: Vec<&Expr> = vec![&s.value];
    if let Some(b) = &s.block {
        exprs.extend(b.inputs.iter().filter_map(|i| i.binding.as_ref()));
        exprs.extend(b.lets.iter().map(|l| &l.value));
        match &b.tail.kind {
            isoline_lang::ast::TailKind::Expr(e) => exprs.push(e),
            isoline_lang::ast::TailKind::Named(es) => exprs.extend(es.iter().map(|e| &e.value)),
            isoline_lang::ast::TailKind::Error => {}
        }
    }
    let mut out = Vec::new();
    for e in exprs {
        e.walk(&mut |x| {
            if let ExprKind::Call { func, .. } = &x.kind
                && let Some(f) = fns.iter().position(|(n, _)| *n == func.name)
                && !out.contains(&f)
            {
                out.push(f);
            }
        });
    }
    out
}

/// Whether `text` parses. A compile without errors parses; otherwise the
/// parser is asked, since a name or type error is not a parse error.
pub fn parses(text: &str, compiled: &Compiled) -> bool {
    !compiled.has_errors()
        || !isoline_lang::parser::parse(text)
            .diagnostics
            .iter()
            .any(|d| d.is_error())
}

/// Whether the parser recovered from the parse errors in `compiled` well
/// enough to edit through: it did not mark the file unrecovered, and every
/// error is an error item's or lies inside a statement, so each shows on a
/// node.
pub fn recovered(compiled: &Compiled) -> bool {
    let file = &compiled.file;
    let claimed = claimed(file);
    !file.unrecovered
        && compiled
            .diagnostics
            .iter()
            .enumerate()
            .filter(|(i, d)| d.is_error() && !claimed.contains(i))
            .all(|(_, d)| {
                d.primary.as_ref().is_some_and(|l| {
                    file.stmts
                        .iter()
                        .any(|s| s.full_span().start <= l.span.start && l.span.end <= s.span.end)
                })
            })
}

/// The diagnostics that belong to error items (as indices).
fn claimed(file: &File) -> Vec<usize> {
    file.errors.iter().map(|e| e.diagnostic).collect()
}

impl Graph {
    /// Rebuild from a fresh compile of `text`, also after a parse error the
    /// parser recovered from; otherwise keep the last good graph, marked
    /// stale.
    pub fn sync(&mut self, text: &str, compiled: &Compiled) {
        if parses(text, compiled) || recovered(compiled) {
            *self = build(text, compiled);
        } else {
            self.stale = true;
        }
    }
}

/// The types the graph shows. A compile with a parse error stops before the
/// checker, so then the recovered statements are checked here for their
/// types only: the checker's diagnostics would be cascades of the parse error.
struct Types {
    blocks: Vec<BlockInfo>,
    let_types: Vec<(usize, Type)>,
    params: Vec<(String, Type)>,
    outputs: Vec<(String, Type)>,
}

impl Types {
    fn of(src: &str, compiled: &Compiled) -> Types {
        if parses(src, compiled) {
            return Types {
                blocks: compiled.blocks.clone(),
                let_types: compiled.let_types.clone(),
                params: compiled
                    .params
                    .iter()
                    .map(|p| (p.name.clone(), p.ty))
                    .collect(),
                outputs: compiled.outputs.clone(),
            };
        }
        let (c, _) = isoline_lang::check::check(&compiled.file, &[]);
        Types {
            blocks: c.blocks,
            let_types: c.let_types,
            params: c.params.into_iter().map(|p| (p.name, p.ty)).collect(),
            outputs: c.outputs.into_iter().map(|o| (o.name, o.ty)).collect(),
        }
    }
}

/// A name referenced by an expression: `name`, or `block.output`.
fn refs(e: &Expr, blocks: &HashMap<&str, &BlockInfo>, out: &mut Vec<(String, Option<String>)>) {
    match &e.kind {
        ExprKind::Name(id) => out.push((id.name.clone(), None)),
        ExprKind::Call {
            func,
            args,
            style: CallStyle::Method { parens: false },
        } if args.len() == 1
            && matches!(&args[0].value.kind, ExprKind::Name(r)
                if blocks.get(r.name.as_str())
                    .is_some_and(|b| b.outputs.iter().any(|o| o.name == func.name))) =>
        {
            let ExprKind::Name(r) = &args[0].value.kind else {
                unreachable!()
            };
            out.push((r.name.clone(), Some(func.name.clone())));
        }
        ExprKind::Call { args, .. } => args.iter().for_each(|a| refs(&a.value, blocks, out)),
        ExprKind::Neg(x) | ExprKind::Paren(x) => refs(x, blocks, out),
        ExprKind::Swizzle { base, .. } => refs(base, blocks, out),
        ExprKind::Binary { lhs, rhs, .. } => {
            refs(lhs, blocks, out);
            refs(rhs, blocks, out);
        }
        ExprKind::Stops(s) => s.iter().for_each(|(a, b)| {
            refs(a, blocks, out);
            refs(b, blocks, out);
        }),
        _ => {}
    }
}

fn op_of(e: &Expr) -> String {
    match &e.kind {
        ExprKind::Call { func, .. } => func.name.clone(),
        ExprKind::Binary { op, .. } => op.symbol().to_string(),
        ExprKind::Color(_) => "#".into(),
        ExprKind::Stops(_) => "[]".into(),
        _ => String::new(),
    }
}

/// The colour literals of statement `s` (attributes not included) that a
/// node shows in its swatch strip: every one whose block input does not
/// already have its own swatch widget (`inputs`, in header order), such as
/// `gradient_map` stops, a colour param's value or a colour in an expression.
fn swatches(
    src: &str,
    tokens: &[isoline_lang::lexer::Token],
    s: &isoline_lang::ast::Stmt,
    inputs: &[Port],
) -> Vec<Swatch> {
    let widgets: Vec<Span> = s
        .block
        .iter()
        .flat_map(|b| b.inputs.iter().zip(inputs))
        .filter_map(|(inp, port)| {
            let x = inp.binding.as_ref()?;
            matches!(&port.binding, Binding::Expr(t)
                if matches!(widgets::parse(t, port.ty), Some(widgets::Lit::Color(_))))
            .then_some(x.span)
        })
        .collect();
    tokens
        .iter()
        .filter(|t| {
            t.tok == isoline_lang::lexer::Tok::Color
                && t.span.start >= s.span.start
                && t.span.end <= s.span.end
                && !widgets.contains(&t.span)
        })
        .filter_map(|t| {
            Some(Swatch {
                span: t.span,
                hex: widgets::Hex::parse(src.get(t.span.range())?)?,
            })
        })
        .collect()
}

/// Build the graph from a compile of `src`; after a parse error, from the
/// statements the parser recovered, with an error node per broken one.
pub fn build(src: &str, compiled: &Compiled) -> Graph {
    let file = &compiled.file;
    let types = Types::of(src, compiled);
    let blocks: HashMap<&str, &BlockInfo> =
        types.blocks.iter().map(|b| (b.name.as_str(), b)).collect();
    let block_at: HashMap<usize, &BlockInfo> = types.blocks.iter().map(|b| (b.stmt, b)).collect();
    let lets: HashMap<usize, Type> = types.let_types.iter().copied().collect();
    let text = |s: Span| src.get(s.range()).unwrap_or("").trim().to_string();
    let tokens = isoline_lang::lexer::lex(src).tokens;

    let mut g = Graph {
        fns: file
            .stmts
            .iter()
            .enumerate()
            .filter(|(_, s)| s.kind == StmtKind::Fn)
            .map(|(i, s)| (s.name.name.clone(), i))
            .collect(),
        ..Graph::default()
    };
    let mut by_name: HashMap<String, usize> = HashMap::new();
    let mut implicit: HashMap<&str, usize> = HashMap::new();
    // The node and output port that `name` (or `name.output`) refers to,
    // adding an implicit node on first use.
    let mut source = |nodes: &mut Vec<Node>,
                      by_name: &HashMap<String, usize>,
                      name: &str,
                      output: Option<&str>|
     -> Option<(usize, usize)> {
        if let Some(&(iname, ty)) = IMPLICIT.iter().find(|(n, _)| *n == name) {
            let i = *implicit.entry(iname).or_insert_with(|| {
                nodes.push(Node {
                    name: iname.into(),
                    kind: None,
                    stmt: None,
                    span: Span::default(),
                    op: String::new(),
                    inputs: Vec::new(),
                    outputs: vec![Port::new(iname, Some(ty))],
                    deps: Vec::new(),
                    layer: 0,
                    row: 0,
                    error: false,
                    collapsed: false,
                    broken: None,
                    swatches: Vec::new(),
                    doc: None,
                    tint: None,
                });
                nodes.len() - 1
            });
            return Some((i, 0));
        }
        let &i = by_name.get(name)?;
        let port = match output {
            Some(o) => nodes[i].outputs.iter().position(|p| p.name == o)?,
            None => 0,
        };
        Some((i, port))
    };

    let n_stmts = file.stmts.len();
    let mut errors = file.errors.iter().enumerate().peekable();
    for i in 0..=n_stmts {
        // The error nodes before statement `i`, in source order, so a later
        // statement can wire to a broken one by name.
        while let Some((j, e)) = errors.next_if(|(_, e)| e.at <= i) {
            let name = broken_name(e);
            let message = compiled
                .diagnostics
                .get(e.diagnostic)
                .map_or_else(String::new, |d| d.message.clone());
            // A broken `let`, `param` or `block` still defines its name.
            let defines = e.name.is_some()
                && matches!(
                    e.kind,
                    Some(StmtKind::Let | StmtKind::Param | StmtKind::Block)
                );
            let me = g.nodes.len();
            g.nodes.push(Node {
                name: name.clone(),
                kind: None,
                stmt: Some(n_stmts + j),
                span: e.span,
                op: String::new(),
                inputs: Vec::new(),
                outputs: if defines {
                    vec![Port::new(&name, None)]
                } else {
                    Vec::new()
                },
                deps: Vec::new(),
                layer: 0,
                row: 0,
                error: true,
                collapsed: false,
                swatches: Vec::new(),
                doc: None,
                tint: None,
                broken: Some(Broken {
                    kind: e.kind,
                    text: {
                        let r = crate::nodecode::broken_region(src, e);
                        src[r.start..r.end].trim().to_string()
                    },
                    message,
                }),
            });
            if defines {
                by_name.entry(name).or_insert(me);
            }
        }
        let Some(s) = file.stmts.get(i) else {
            break;
        };
        // A `fn` is a template, not a node (docs/DESIGN.md §5.8.7).
        if matches!(s.kind, StmtKind::Set | StmtKind::Fn) {
            continue;
        }
        let mut node = Node {
            name: s.name.name.clone(),
            kind: Some(s.kind),
            stmt: Some(i),
            span: s.span,
            op: String::new(),
            inputs: Vec::new(),
            outputs: Vec::new(),
            deps: Vec::new(),
            layer: 0,
            row: 0,
            error: false,
            collapsed: s.attr("collapsed").is_some(),
            broken: None,
            swatches: Vec::new(),
            doc: doc_attr(s),
            tint: color_attr(src, s),
        };
        let mut edges: Vec<Edge> = Vec::new();
        match s.kind {
            StmtKind::Block => {
                // Ports from the checker's block info, or from the AST (untyped)
                // if the checker never saw the block.
                if let Some(b) = block_at.get(&i) {
                    for (k, inp) in b.inputs.iter().enumerate() {
                        let mut port = Port::new(&inp.name, inp.ty);
                        let wired = match (&inp.wire, inp.binding_span) {
                            (Some(w), _) => {
                                source(&mut g.nodes, &by_name, &w.node, w.output.as_deref())
                            }
                            // A bare implicit name (`p = uv`) is a wire too.
                            (None, Some(sp)) if IMPLICIT.iter().any(|(n, _)| *n == text(sp)) => {
                                source(&mut g.nodes, &by_name, &text(sp), None)
                            }
                            _ => None,
                        };
                        port.binding = match (wired, inp.binding_span) {
                            (Some((from, out)), _) => {
                                edges.push(Edge {
                                    from,
                                    out,
                                    to: 0,
                                    input: k,
                                });
                                Binding::Wire
                            }
                            (None, Some(sp)) => Binding::Expr(text(sp)),
                            (None, None) => Binding::None,
                        };
                        node.inputs.push(port);
                    }
                    node.outputs = b.outputs.iter().map(|o| Port::new(&o.name, o.ty)).collect();
                } else if let Some(b) = &s.block {
                    let ty = |t: &Option<isoline_lang::ast::Ident>| {
                        t.as_ref().and_then(|t| Type::from_name(&t.name))
                    };
                    for inp in &b.inputs {
                        let mut port = Port::new(&inp.name.name, ty(&inp.ty));
                        if let Some(x) = &inp.binding {
                            port.binding = Binding::Expr(text(x.span));
                        }
                        node.inputs.push(port);
                    }
                    node.outputs = b
                        .outputs
                        .iter()
                        .map(|o| Port::new(&o.name.name, ty(&o.ty)))
                        .collect();
                }
            }
            kind => {
                let ty = match kind {
                    StmtKind::Param => types
                        .params
                        .iter()
                        .find(|p| p.0 == s.name.name)
                        .map(|p| p.1),
                    StmtKind::Out => types
                        .outputs
                        .iter()
                        .find(|(n, _)| *n == s.name.name)
                        .map(|(_, t)| *t),
                    _ => lets.get(&i).copied(),
                };
                node.op = op_of(&s.value);
                let mut names = Vec::new();
                refs(&s.value, &blocks, &mut names);
                for (name, output) in &names {
                    if let Some((from, out)) =
                        source(&mut g.nodes, &by_name, name, output.as_deref())
                    {
                        edges.push(Edge {
                            from,
                            out,
                            to: 0,
                            input: 0,
                        });
                    }
                }
                if !edges.is_empty() {
                    let mut port = Port::new("in", if kind == StmtKind::Out { ty } else { None });
                    port.binding = Binding::Wire;
                    node.inputs.push(port);
                }
                if kind != StmtKind::Out {
                    node.outputs.push(Port::new(&s.name.name, ty));
                }
            }
        }
        node.swatches = swatches(src, &tokens, s, &node.inputs);
        // Implicit nodes may have been added while resolving inputs, so this
        // node's index is only known now.
        let me = g.nodes.len();
        let mut unique: Vec<Edge> = Vec::new();
        for mut e in edges {
            e.to = me;
            if !unique.contains(&e) {
                unique.push(e);
            }
            if !node.deps.contains(&e.from) {
                node.deps.push(e.from);
            }
        }
        node.layer = node
            .deps
            .iter()
            .map(|&d| g.nodes[d].layer + 1)
            .max()
            .unwrap_or(0);
        for f in fn_calls(s, &g.fns) {
            g.calls.push((me, f));
        }
        g.nodes.push(node);
        g.edges.extend(unique);
        if s.kind != StmtKind::Out {
            by_name.entry(s.name.name.clone()).or_insert(me);
        }
    }

    // Error marks: an error diagnostic whose primary span lies in the node.
    // An error item's own error marks its error node only, even when it
    // points at the token after it.
    let claimed = claimed(file);
    for (_, d) in compiled
        .diagnostics
        .iter()
        .enumerate()
        .filter(|(i, d)| d.is_error() && !claimed.contains(i))
    {
        let Some(l) = &d.primary else { continue };
        for n in g.nodes.iter_mut().filter(|n| n.stmt.is_some()) {
            if n.span.start <= l.span.start && l.span.end <= n.span.end {
                n.error = true;
            }
        }
    }

    // A parse error: built from what the parser recovered. If it did not
    // recover, this graph is only a best effort.
    if !parses(src, compiled) {
        g.recovered = recovered(compiled);
        g.stale = !g.recovered;
    }

    // Outputs go in the last layer so they line up on the right.
    let last = g.nodes.iter().map(|n| n.layer).max().unwrap_or(0);
    for n in &mut g.nodes {
        if n.kind == Some(StmtKind::Out) {
            n.layer = last.max(1);
        }
    }
    let mut rows: HashMap<usize, usize> = HashMap::new();
    for n in &mut g.nodes {
        let r = rows.entry(n.layer).or_default();
        n.row = *r;
        *r += 1;
    }
    g
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use isoline_lang::ast::File;

    fn compile(src: &str) -> Compiled {
        crate::doc::compile_at(src, 16)
    }

    fn graph(src: &str) -> Graph {
        build(src, &compile(src))
    }

    fn find<'a>(g: &'a Graph, name: &str, kind: Option<StmtKind>) -> (usize, &'a Node) {
        let i = g
            .nodes
            .iter()
            .position(|n| n.name == name && n.kind == kind)
            .unwrap_or_else(|| panic!("no node {name} {kind:?}"));
        (i, &g.nodes[i])
    }

    /// A graph with passes (docs/DESIGN.md §19) builds; a `pass` item is a
    /// plain node until the canvas shows passes (§19.9).
    #[test]
    fn pass_items_are_nodes() {
        let src = include_str!("../../../tests/passes/blur.isoline");
        let c = compile(src);
        assert!(!c.has_errors(), "{:?}", c.diagnostics);
        assert!(c.has_passes());
        let g = build(src, &c);
        for name in ["mask", "soft_x", "soft"] {
            find(&g, name, Some(StmtKind::Pass));
        }
        find(&g, "height", Some(StmtKind::Out));
    }

    /// A block-form graph: a two-output block, wires to specific output ports,
    /// a literal binding, an expression binding and an implicit-value wire.
    pub const BLOCKS: &str = "\
param scale: int = 6 in 1..32
param sea = 0.45

#[pos(40, 60)]
block terrain(freq: int = scale, sea: float = sea) -> (height: float, coast: float) {
    let h = ridged(uv, freq=freq, octaves=5)
    (height: h, coast: h |> smoothstep(sea - 0.02, sea + 0.02))
}

block shade(h: float = terrain.height, m: float = terrain.coast, p = uv, soft: float = 0.004, k: float = sea * 2) -> (c: color, d: sdf) {
    (c: mix(#000000, #ffffff, h * m), d: as_sdf(length(p) - soft * k))
}

let warp = curl(uv, freq=3) * 0.02
let lit  = terrain.height.at(uv + warp)

out height = lit
out coast  = terrain.coast
out albedo = shade.c
";

    #[test]
    fn block_graph_kinds_ports_and_edges() {
        let c = compile(BLOCKS);
        assert!(!c.has_errors(), "{:?}", c.diagnostics);
        let g = build(BLOCKS, &c);
        let (uv, uvn) = find(&g, "uv", None);
        assert_eq!(uvn.outputs[0].ty, Some(Type::Vec2));
        let (scale, sn) = find(&g, "scale", Some(StmtKind::Param));
        assert_eq!(sn.outputs[0].ty, Some(Type::Int));
        assert!(sn.inputs.is_empty());
        let (sea, _) = find(&g, "sea", Some(StmtKind::Param));

        let (t, tn) = find(&g, "terrain", Some(StmtKind::Block));
        assert!(tn.is_block());
        let names = |ps: &[Port]| ps.iter().map(|p| p.name.clone()).collect::<Vec<_>>();
        let types = |ps: &[Port]| ps.iter().map(|p| p.ty).collect::<Vec<_>>();
        assert_eq!(names(&tn.inputs), ["freq", "sea"]);
        assert_eq!(types(&tn.inputs), [Some(Type::Int), Some(Type::Float)]);
        assert_eq!(names(&tn.outputs), ["height", "coast"]);
        assert_eq!(types(&tn.outputs), [Some(Type::Float), Some(Type::Float)]);
        assert!(tn.inputs.iter().all(|p| p.binding == Binding::Wire));

        let (sh, shn) = find(&g, "shade", Some(StmtKind::Block));
        assert_eq!(shn.inputs.len(), 5);
        assert_eq!(
            types(&shn.inputs),
            [
                Some(Type::Float),
                Some(Type::Float),
                Some(Type::Vec2),
                Some(Type::Float),
                Some(Type::Float)
            ]
        );
        assert_eq!(types(&shn.outputs), [Some(Type::Color), Some(Type::Sdf)]);
        assert_eq!(shn.inputs[3].binding, Binding::Expr("0.004".into()));
        assert_eq!(shn.inputs[4].binding, Binding::Expr("sea * 2".into()));

        let (warp, wn) = find(&g, "warp", Some(StmtKind::Let));
        assert_eq!(wn.outputs[0].ty, Some(Type::Vec2));
        assert_eq!(wn.op, "*");
        let (lit, ln) = find(&g, "lit", Some(StmtKind::Let));
        assert_eq!(ln.inputs.len(), 1);
        assert_eq!(ln.outputs[0].ty, Some(Type::Float));
        let (o_h, ohn) = find(&g, "height", Some(StmtKind::Out));
        assert!(ohn.outputs.is_empty());
        assert_eq!(ohn.inputs[0].ty, Some(Type::Float));
        let (o_c, _) = find(&g, "coast", Some(StmtKind::Out));
        let (o_a, oan) = find(&g, "albedo", Some(StmtKind::Out));
        assert_eq!(oan.inputs[0].ty, Some(Type::Color));

        let e = |from, out, to, input| Edge {
            from,
            out,
            to,
            input,
        };
        let want = [
            e(scale, 0, t, 0),
            e(sea, 0, t, 1),
            // Each to its own output port of `terrain`.
            e(t, 0, sh, 0),
            e(t, 1, sh, 1),
            e(uv, 0, sh, 2),
            e(uv, 0, warp, 0),
            e(t, 0, lit, 0),
            e(uv, 0, lit, 0),
            e(warp, 0, lit, 0),
            e(lit, 0, o_h, 0),
            e(t, 1, o_c, 0),
            e(sh, 0, o_a, 0),
        ];
        for w in &want {
            assert!(g.edges.contains(w), "missing {w:?} in {:?}", g.edges);
        }
        assert_eq!(g.edges.len(), want.len(), "{:?}", g.edges);
        // No edge for the literal or expression bindings.
        assert!(!g.edges.iter().any(|e| e.to == sh && e.input >= 3));
        assert!(g.nodes.iter().all(|n| !n.error));
        assert!(g.nodes[o_a].layer > g.nodes[sh].layer);
    }

    #[test]
    fn doc_and_color_attributes_reach_the_node() {
        let src = "#[doc(\"The \\\"base\\\" height\"), color(#5f87af)]\nlet h = fbm(uv)\n\
                   #[color(#abc), color(#ff000080)]\nparam k = 1.0\n\
                   #[doc(3), color(red)]\nout o = h * k\n";
        let g = graph(src);
        let (_, h) = find(&g, "h", Some(StmtKind::Let));
        assert_eq!(h.doc.as_deref(), Some("The \"base\" height"));
        assert_eq!(h.tint, Some([0x5f, 0x87, 0xaf, 0xff]));
        // The last `color` wins; alpha is kept.
        let (_, k) = find(&g, "k", Some(StmtKind::Param));
        assert_eq!(k.tint, Some([0xff, 0, 0, 0x80]));
        assert_eq!(k.doc, None);
        // Malformed arguments (W0006) are ignored.
        let (_, o) = find(&g, "o", Some(StmtKind::Out));
        assert_eq!((o.doc.as_deref(), o.tint), (None, None));
        let (_, uv) = find(&g, "uv", None);
        assert_eq!((uv.doc.as_deref(), uv.tint), (None, None));
    }

    #[test]
    fn param_and_implicit_wires_are_secondary() {
        let g = graph(BLOCKS);
        let name = |i: usize| g.nodes[i].name.as_str();
        let mut dashed: Vec<(&str, &str)> = Vec::new();
        let mut solid: Vec<(&str, &str)> = Vec::new();
        for e in &g.edges {
            let pair = (name(e.from), name(e.to));
            if secondary(&g.nodes, e) {
                dashed.push(pair);
            } else {
                solid.push(pair);
            }
        }
        // Params and `uv` feed secondary wires...
        for w in [
            ("scale", "terrain"),
            ("sea", "terrain"),
            ("uv", "shade"),
            ("uv", "warp"),
            ("uv", "lit"),
        ] {
            assert!(dashed.contains(&w), "{w:?} should be dashed: {dashed:?}");
        }
        // ...everything else is solid, `.at()` lookups and outs included.
        for w in [
            ("terrain", "shade"),
            ("terrain", "lit"),
            ("warp", "lit"),
            ("lit", "height"),
            ("shade", "albedo"),
        ] {
            assert!(solid.contains(&w), "{w:?} should be solid: {solid:?}");
        }
        assert!(
            dashed
                .iter()
                .all(|(f, _)| ["scale", "sea", "uv"].contains(f))
        );
        // A param reading another param is a secondary wire too.
        let g = graph("param a = 1.0\nparam b = a * 2.0\nlet c = b\nout o = c\n");
        let e = g.edges.iter().find(|e| g.nodes[e.to].name == "b").unwrap();
        assert!(secondary(&g.nodes, e));
    }

    #[test]
    fn errors_mark_their_node() {
        let src = BLOCKS.replace("length(p) - soft * k", "length(p) - nope");
        let g = graph(&src);
        let (_, shade) = find(&g, "shade", Some(StmtKind::Block));
        assert!(shade.error);
        assert!(g.nodes.iter().filter(|n| n.error).count() == 1);
        // An unconnected input: no binding, still typed by its annotation.
        let src = BLOCKS.replace("soft: float = 0.004", "soft: float");
        let g = graph(&src);
        let (_, shade) = find(&g, "shade", Some(StmtKind::Block));
        assert!(shade.error);
        assert_eq!(shade.inputs[3].binding, Binding::None);
        assert_eq!(shade.inputs[3].ty, Some(Type::Float));
    }

    #[test]
    fn last_good_graph_is_kept_when_recovery_fails() {
        let mut g = Graph::default();
        g.sync(BLOCKS, &compile(BLOCKS));
        let good = g.clone();
        assert!(!good.stale && !good.recovered);
        // `shade` loses its `}`: its body takes in the top-level `let warp`,
        // so the graph can't follow the text.
        let broken = BLOCKS.replace("soft * k))\n}", "soft * k))");
        let c = compile(&broken);
        assert!(c.file.unrecovered);
        assert!(!parses(&broken, &c) && !recovered(&c));
        g.sync(&broken, &c);
        assert!(g.stale);
        assert_eq!(g.nodes, good.nodes);
        assert_eq!(g.edges, good.edges);
        // A `{` that is never closed hides what follows it.
        let swallowed = "let a = {\nlet b = 1\nout o = b";
        let c = compile(swallowed);
        assert!(c.file.unrecovered && !recovered(&c));
        g.sync(swallowed, &c);
        assert!(g.stale);
        assert_eq!(g.nodes, good.nodes);
        // A name error is not a parse error: the graph follows the text.
        let unknown = BLOCKS.replace("shade.c", "shade.nope");
        g.sync(&unknown, &compile(&unknown));
        assert!(!g.stale);
        assert!(find(&g, "albedo", Some(StmtKind::Out)).1.error);
        assert!(g.nodes.len() == good.nodes.len());
    }

    #[test]
    fn recovered_parse_errors_give_error_nodes() {
        let good = graph(BLOCKS);
        // A broken plain `let`: every other node stays, typed, and `lit`
        // still wires to the broken `warp`.
        let broken = BLOCKS.replace("curl(uv, freq=3) * 0.02", "curl(uv, freq=3) *");
        let c = compile(&broken);
        assert!(!parses(&broken, &c) && recovered(&c));
        assert_eq!(c.error_count(), 1, "{:?}", c.diagnostics);
        let mut g = Graph::default();
        g.sync(&broken, &c);
        assert!(g.recovered && !g.stale);
        assert_eq!(g.nodes.len(), good.nodes.len());
        let (w, wn) = find(&g, "warp", None);
        assert!(wn.error);
        let b = wn.broken.as_ref().unwrap();
        assert_eq!(b.kind, Some(StmtKind::Let));
        assert_eq!(b.text, "let warp = curl(uv, freq=3) *");
        assert!(b.message.starts_with("expected"), "{}", b.message);
        assert_eq!(wn.stmt, Some(c.file.stmts.len()));
        assert!(matches!(
            item(&c.file, wn.stmt.unwrap()),
            Some(Item::Error(_))
        ));
        assert_eq!(&broken[wn.span.range()], b.text);
        let (lit, _) = find(&g, "lit", Some(StmtKind::Let));
        assert!(g.edges.iter().any(|e| e.from == w && e.to == lit));
        let (_, t) = find(&g, "terrain", Some(StmtKind::Block));
        assert_eq!(t.outputs[0].ty, Some(Type::Float));
        assert!(!t.error);
        assert_eq!(g.nodes.iter().filter(|n| n.error).count(), 1);
        assert!(broken_subtitle(b).contains("✗ expected"));

        // An error inside a block body keeps the block, marked.
        let broken = BLOCKS.replace("(height: h,", "(height: h,,");
        let c = compile(&broken);
        assert!(recovered(&c) && c.file.errors.is_empty());
        let g = build(&broken, &c);
        assert!(g.recovered);
        assert!(find(&g, "terrain", Some(StmtKind::Block)).1.error);
        assert_eq!(g.nodes.len(), good.nodes.len());

        // Junk with no keyword: a `?` node with no ports.
        let junk = "3 + 4\nlet a = 1\nout o = a";
        let g = graph(junk);
        let (_, q) = find(&g, "?", None);
        assert!(q.broken.is_some() && q.outputs.is_empty() && q.inputs.is_empty());
        assert_eq!(q.broken.as_ref().unwrap().text, "3 + 4");
    }

    /// The graph builder before blocks, kept to check that flat files give
    /// the same graph.
    type Legacy = (
        String,
        Option<StmtKind>,
        Option<usize>,
        String,
        Vec<usize>,
        usize,
        usize,
    );

    fn legacy(file: &File) -> Vec<Legacy> {
        struct N {
            name: String,
            kind: Option<StmtKind>,
            stmt: Option<usize>,
            op: String,
            deps: Vec<usize>,
            layer: usize,
            row: usize,
        }
        let mut nodes: Vec<N> = Vec::new();
        let mut by_name: HashMap<String, usize> = HashMap::new();
        let mut uv: Option<usize> = None;
        for (i, s) in file.stmts.iter().enumerate() {
            if s.kind == StmtKind::Set {
                continue;
            }
            let mut deps = Vec::new();
            s.value.walk(&mut |e| {
                if let ExprKind::Name(id) = &e.kind {
                    let d = if id.name == "uv" {
                        Some(*uv.get_or_insert_with(|| {
                            nodes.push(N {
                                name: "uv".into(),
                                kind: None,
                                stmt: None,
                                op: String::new(),
                                deps: Vec::new(),
                                layer: 0,
                                row: 0,
                            });
                            nodes.len() - 1
                        }))
                    } else {
                        by_name.get(&id.name).copied()
                    };
                    if let Some(d) = d
                        && !deps.contains(&d)
                    {
                        deps.push(d);
                    }
                }
            });
            let layer = deps.iter().map(|&d| nodes[d].layer + 1).max().unwrap_or(0);
            nodes.push(N {
                name: s.name.name.clone(),
                kind: Some(s.kind),
                stmt: Some(i),
                op: op_of(&s.value),
                deps,
                layer,
                row: 0,
            });
            if s.kind != StmtKind::Out {
                by_name
                    .entry(s.name.name.clone())
                    .or_insert(nodes.len() - 1);
            }
        }
        let last = nodes.iter().map(|n| n.layer).max().unwrap_or(0);
        for n in &mut nodes {
            if n.kind == Some(StmtKind::Out) {
                n.layer = last.max(1);
            }
        }
        let mut rows: HashMap<usize, usize> = HashMap::new();
        for n in &mut nodes {
            let r = rows.entry(n.layer).or_default();
            n.row = *r;
            *r += 1;
        }
        nodes
            .into_iter()
            .map(|n| (n.name, n.kind, n.stmt, n.op, n.deps, n.layer, n.row))
            .collect()
    }

    #[test]
    fn flat_examples_give_the_same_graph_as_before() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples");
        for name in ["bricks", "cells", "marble", "tiles"] {
            let src = std::fs::read_to_string(format!("{dir}/{name}.isoline")).unwrap();
            let c = compile(&src);
            let g = build(&src, &c);
            let now: Vec<_> = g
                .nodes
                .iter()
                .map(|n| {
                    (
                        n.name.clone(),
                        n.kind,
                        n.stmt,
                        n.op.clone(),
                        n.deps.clone(),
                        n.layer,
                        n.row,
                    )
                })
                .collect();
            assert_eq!(now, legacy(&c.file), "{name}");
            // One edge per dependency, into the single input.
            let deps: usize = g.nodes.iter().map(|n| n.deps.len()).sum();
            assert_eq!(g.edges.len(), deps, "{name}");
            assert!(g.edges.iter().all(|e| e.out == 0 && e.input == 0));
            assert!(g.nodes.iter().all(|n| !n.error));
            // Every let, param and out is typed.
            for n in &g.nodes {
                for p in n
                    .outputs
                    .iter()
                    .chain(n.inputs.iter().filter(|_| n.kind == Some(StmtKind::Out)))
                {
                    assert!(p.ty.is_some(), "{name}: {} {:?} untyped", n.name, n.kind);
                }
            }
        }
    }

    #[test]
    fn layers_follow_dependencies() {
        let g = graph("param k = 2\nlet a = fbm(uv, freq=k)\nlet b = a * 2\nout x = b\nout y = a");
        let layer = |n: &str, k| find(&g, n, k).1.layer;
        assert_eq!(layer("uv", None), 0);
        assert_eq!(layer("k", Some(StmtKind::Param)), 0);
        assert_eq!(layer("a", Some(StmtKind::Let)), 1);
        assert_eq!(find(&g, "a", Some(StmtKind::Let)).1.op, "fbm");
        assert_eq!(layer("b", Some(StmtKind::Let)), 2);
        assert_eq!(layer("x", Some(StmtKind::Out)), 3);
        assert_eq!(
            layer("y", Some(StmtKind::Out)),
            3,
            "outputs align in the last layer"
        );
    }

    // ---- functions (#68) ----

    pub(crate) const FNS: &str = "#[doc(\"A ring of radius r\")]
fn ring(p: vec2, r: float, w: float = 0.02) -> sdf = circle(p, r) |> onion(w)

fn tile(p: vec2, n: int) -> vec2 {
    let q = fract(p * n)
    q - 0.5
}

let shape = ring(tile(uv, 4), 0.3)
let m     = shape |> fill
out o     = m
";

    #[test]
    fn fns_are_not_nodes_and_their_calls_are_operations() {
        let g = graph(FNS);
        assert!(g.nodes.iter().all(|n| n.name != "ring" && n.name != "tile"));
        assert_eq!(
            g.fns,
            vec![("ring".to_string(), 0), ("tile".to_string(), 1)]
        );
        let (i, shape) = find(&g, "shape", Some(StmtKind::Let));
        assert_eq!(shape.op, "ring");
        assert!(!shape.error);
        // Both fns it calls, for "go to fn" in its menu; `m` calls none.
        assert_eq!(called_fns(&g, i), vec![("ring", 0), ("tile", 1)]);
        let (m, _) = find(&g, "m", Some(StmtKind::Let));
        assert!(called_fns(&g, m).is_empty());
        // `shape` is still wired from `uv`, an argument of the call.
        assert!(
            g.edges
                .iter()
                .any(|e| e.to == i && g.nodes[e.from].name == "uv")
        );
    }

    #[test]
    fn fns_called_in_a_block_body() {
        let src = "fn half(x: float) -> float = x * 0.5\nblock b(v: float = 1.0) -> o: float {\n    half(v)\n}\nout o = b";
        let g = graph(src);
        let (i, _) = find(&g, "b", Some(StmtKind::Block));
        assert_eq!(called_fns(&g, i), vec![("half", 0)]);
    }
}
