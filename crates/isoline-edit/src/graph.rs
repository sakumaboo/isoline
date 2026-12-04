//! The graph view model, derived from a compile (docs/reference/language.md).
//!
//! Node kinds:
//!
//! - **block**: one input port per declared input and one output port per
//!   declared output, typed by the checker ([`isoline_lang::BlockInfo`]);
//! - **call `let`** (#85): a `let` whose value is one builtin or `fn` call
//!   (or a single pipe): one input row per parameter of the callee
//!   ([`Form::Call`], [`crate::args`]), wired, holding a value widget or the
//!   parameter's default, or a read-only expression chip;
//! - **expression `let`** (#85): any other `let`: one input row per term of
//!   its value, in source order ([`Form::Expr`], #179): each use of a name,
//!   wired to its source (#180), and each literal operand, a value (#94);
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

use std::cell::RefCell;
use std::collections::HashMap;

use isoline_core::Type;
use isoline_lang::ast::{CallStyle, ErrorItem, Expr, ExprKind, File, Stmt, StmtKind};
use isoline_lang::{BlockInfo, Compiled, Span};

use crate::instances::DUPLICATE_STEP;
use crate::literal as widgets;

/// Implicit values shown as source nodes when referenced: the inputs `uv`
/// and `texel`, and the constants `pi` and `tau` (#177). A constant
/// expression of `pi` and `tau` given as a value (`tau / 4`) is a value
/// field instead ([`crate::literal::constant`]).
pub const IMPLICIT: [(&str, Type); 4] = [
    ("uv", Type::Vec2),
    ("texel", Type::Vec2),
    ("pi", Type::Float),
    ("tau", Type::Float),
];

/// The type of implicit value `name` ([`IMPLICIT`]).
pub fn implicit_type(name: &str) -> Option<Type> {
    IMPLICIT.iter().find(|(n, _)| *n == name).map(|(_, t)| *t)
}

/// What feeds an input port.
#[derive(Clone, Debug, PartialEq)]
pub enum Binding {
    /// An edge arrives here.
    Wire,
    /// A literal or an expression, with its source text (no edge).
    Expr(String),
    /// An omitted call argument: the parameter's default, as source text
    /// (#85). Drawn dimmed; editing it writes a named argument.
    Default(String),
    /// A call argument that is neither a single name nor a literal
    /// (`uv + offset`): a read-only chip, with an edge from every name it
    /// reads (#85).
    Chip(String),
    /// A required shape or field input that nothing feeds yet (#191): the
    /// expression placeholder a new node writes so the file compiles
    /// ([`crate::palette::stand_in`]), as source text. Drawn as an empty
    /// port; wiring into it replaces the text as for any argument.
    Placeholder(String),
    /// Nothing: an unconnected block input (E0220), or a plain node's input.
    None,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Port {
    pub name: String,
    /// The checker's type; `None` when it is not known.
    pub ty: Option<Type>,
    pub binding: Binding,
    /// An enum parameter's choices, shown as a dropdown (#85).
    pub options: &'static [&'static str],
    /// A path parameter's file extensions (#99): the row is a path row.
    pub path: Option<&'static [&'static str]>,
    /// A path row whose file can't be read (#99).
    pub missing: bool,
}

impl Port {
    fn new(name: impl Into<String>, ty: Option<Type>) -> Port {
        Port {
            name: name.into(),
            ty,
            binding: Binding::None,
            options: &[],
            path: None,
            missing: false,
        }
    }

    /// A path row's path, unquoted (#99); `None` for another row or when it
    /// is not a string literal.
    pub fn path_value(&self) -> Option<String> {
        self.path?;
        match &self.binding {
            Binding::Expr(t) => unquote(t),
            _ => None,
        }
    }
}

/// The text of the string literal `t` (`"a\"b"` → `a"b`).
pub fn unquote(t: &str) -> Option<String> {
    let inner = t.trim().strip_prefix('"')?.strip_suffix('"')?;
    let mut s = String::new();
    let mut esc = false;
    for c in inner.chars() {
        if esc || c != '\\' {
            s.push(c);
            esc = false;
        } else {
            esc = true;
        }
    }
    Some(s)
}

/// How a node shows its inputs.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Form {
    /// `param`, `out`, implicit values and error nodes: a small box with at
    /// most one input port and one output port.
    #[default]
    Compact,
    /// A block: a header and one row per input and output.
    Block,
    /// A call `let` (#85): one row per parameter, `func` named in the
    /// subtitle. `slots[k]` is the argument row `k` takes, by index into the
    /// call's arguments (the piped value is argument 0), if one is written.
    Call {
        func: String,
        slots: Vec<Option<usize>>,
    },
    /// An expression `let` (#85): input `k` is term `rows[k]` of its value
    /// ([`crate::args::terms`]), in source order: a use of a name, wired,
    /// or a literal operand (#94, #179, #180).
    Expr(Vec<usize>),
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
    /// What the node computes: the function of a call node (`fbm`),
    /// `expression` for an expression node, empty for blocks (#85).
    pub op: String,
    /// How it shows its inputs (#85).
    pub form: Form,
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
    /// An implicit value's node: always one consumer's own (#94, #108,
    /// [`crate::instances`]); `None` for a transient one and every other.
    pub instance: Option<crate::instances::Instance>,
    /// A `uv` / `texel` node placed from the palette but not wired yet
    /// (#97): it has no text, lives for the session only, and is saved as
    /// its consumer's own instance once wired. The id keeps it apart from
    /// other transient nodes.
    pub transient: Option<u32>,
    /// A `pass` item's subtitle, `pass 512² wrap` (docs/design/passes.md).
    pub pass: Option<String>,
    /// The multi-pass builtins the statement calls (`blur`, …): the node's
    /// multi-pass badge (#79, #163, [`crate::passes::multipass_calls`]).
    pub multipass: Vec<String>,
    /// An `out`'s export settings (`#[export]`, `#[size]`, #152, #215);
    /// `None` on every other node.
    pub out: Option<isoline_lang::outputs::OutSettings>,
}

/// A colour literal or colour constructor call (#98) in a node's statement,
/// edited by a swatch on the node.
#[derive(Clone, Debug, PartialEq)]
pub struct Swatch {
    pub span: Span,
    pub hex: widgets::Hex,
    /// A constructor call with a wired (per-pixel) argument: the swatch
    /// shows "per-pixel" and has no picker; `hex` is a placeholder.
    pub per_pixel: bool,
}

impl Node {
    pub fn is_block(&self) -> bool {
        self.kind == Some(StmtKind::Block)
    }

    /// Whether the node has a header and a row per port: a block, a call
    /// node or an expression node (#85).
    pub fn has_rows(&self) -> bool {
        self.form != Form::Compact
    }

    /// Whether wires go into the node's input rows one by one, never onto
    /// its body: a block or a call node. An expression node also takes a
    /// wire on its body, as its source input (the M5 rule).
    pub fn per_port(&self) -> bool {
        matches!(self.form, Form::Block | Form::Call { .. })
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

/// Whether wire `e` is *secondary* (#42, docs/guides/editor.md): it does not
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

    /// Replace the transient nodes (#97) by `list`, as `(id, name)`: they go
    /// after every node built from the text, with no edges, so the indices
    /// of the others hold. The canvas keeps the list; the app calls this
    /// after each build.
    pub fn set_transients(&mut self, list: &[(u32, String)]) {
        self.nodes.retain(|n| n.transient.is_none());
        self.nodes
            .extend(list.iter().map(|(id, name)| transient_node(name, *id)));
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

pub fn op_of(e: &Expr) -> String {
    match &e.kind {
        ExprKind::Call { func, .. } => func.name.clone(),
        ExprKind::Binary { op, .. } => op.symbol().to_string(),
        ExprKind::Color(_) => "#".into(),
        ExprKind::Stops(_) => "[]".into(),
        _ => String::new(),
    }
}

/// The colour literals of statement `s` (attributes not included) that a
/// node shows in its swatch strip: every one whose block input or call
/// argument does not already have its own swatch widget (`inputs`, in row
/// order; `form` maps a call node's rows to its arguments), such as
/// `gradient_map` stops, a colour param's value or a colour in an expression.
fn swatches(src: &str, s: &isoline_lang::ast::Stmt, inputs: &[Port], form: &Form) -> Vec<Swatch> {
    let is_swatch = |port: &Port| {
        matches!(&port.binding, Binding::Expr(t)
            if matches!(widgets::parse(t, port.ty), Some(widgets::Lit::Color(_))))
    };
    let mut widgets: Vec<Span> = s
        .block
        .iter()
        .flat_map(|b| b.inputs.iter().zip(inputs))
        .filter_map(|(inp, port)| {
            let x = inp.binding.as_ref()?;
            is_swatch(port).then_some(x.span)
        })
        .collect();
    // An expression's colour operands are rows with a swatch (#94).
    if matches!(form, Form::Expr(_)) {
        widgets.extend(
            crate::args::operands(&s.value)
                .iter()
                .filter(|o| matches!(o.lit.kind, ExprKind::Color(_)))
                .map(|o| o.lit.span),
        );
    }
    if let (Form::Call { slots, .. }, ExprKind::Call { args, .. }) = (form, &s.value.kind) {
        for (port, slot) in inputs.iter().zip(slots) {
            if let Some(a) = slot.and_then(|a| args.get(a))
                && is_swatch(port)
            {
                widgets.push(a.value.span);
            }
        }
    }
    // Colour literals and colour constructor calls (#98), outermost only.
    let base = s.span.start;
    let Some(text) = src.get(s.span.range()) else {
        return Vec::new();
    };
    let mut out: Vec<Swatch> = Vec::new();
    for (sp, hex) in widgets::colours(text) {
        let span = Span {
            start: sp.start + base,
            end: sp.end + base,
        };
        let inside = |o: &Span| o.start <= span.start && span.end <= o.end;
        if widgets.iter().any(inside) || out.iter().any(|w| inside(&w.span)) {
            continue;
        }
        out.push(Swatch {
            span,
            hex: hex.unwrap_or_default(),
            per_pixel: hex.is_none(),
        });
    }
    out
}

/// Resolves a name (or `name.output`) to its node and output port.
type Resolve<'a> = dyn FnMut(&str, Option<&str>) -> Option<(usize, usize)> + 'a;

/// The rows of a call node (#85): one per parameter `ps` of the callee,
/// argument `slots[k]` of `args` feeding row `k`. A single name (or
/// `block.output`) that resolves (`source`) is a wire; a literal, or an
/// enum choice, a value widget; an omitted argument the parameter's
/// default; anything else a chip, with an edge from every name it reads.
fn call_rows(
    ps: &[crate::args::Param],
    slots: &[Option<usize>],
    args: &[isoline_lang::ast::Arg],
    text: &dyn Fn(Span) -> String,
    blocks: &HashMap<&str, &BlockInfo>,
    edges: &mut Vec<Edge>,
    source: &mut Resolve<'_>,
) -> Vec<Port> {
    let mut rows: Vec<Port> = ps
        .iter()
        .map(|p| {
            let mut port = Port::new(&p.name, p.ty);
            port.options = p.options;
            port.path = p.exts;
            port.binding = p.default.clone().map_or(Binding::None, Binding::Default);
            port
        })
        .collect();
    // Arguments in source order, so edges (and deps) come in
    // first-reference order.
    for (a, arg) in args.iter().enumerate() {
        let Some(k) = slots.iter().position(|&x| x == Some(a)) else {
            continue;
        };
        let v = &arg.value;
        let vt = text(v.span);
        // A new node's stand-in for an unwired shape or field input
        // (#191): an empty port, with no edge (or `uv` node) for the `uv`
        // it reads.
        if ps[k].placeholder == Some(vt.as_str()) {
            rows[k].binding = Binding::Placeholder(vt);
            continue;
        }
        let mut names = Vec::new();
        refs(v, blocks, &mut names);
        let single = match &v.kind {
            ExprKind::Name(_) => true,
            ExprKind::Call {
                style: CallStyle::Method { parens: false },
                ..
            } => names.len() == 1 && names[0].1.is_some(),
            _ => false,
        };
        // A constant expression (`tau / 4`, #177) is a value field showing
        // its result, with no `pi` or `tau` node or edge.
        let constant = !single && widgets::constant(&vt).is_some();
        let wired: Vec<(usize, usize)> = if constant {
            Vec::new()
        } else {
            names
                .iter()
                .filter_map(|(n, o)| source(n, o.as_deref()))
                .collect()
        };
        rows[k].binding = if single && wired.len() == 1 {
            Binding::Wire
        } else if constant
            || crate::ports::is_literal(v)
            // A vector of numbers (#173): a drag field per component.
            || matches!(widgets::parse(&vt, rows[k].ty), Some(widgets::Lit::Vec(..)))
            || (matches!(v.kind, ExprKind::Name(_)) && rows[k].options.contains(&vt.as_str()))
            || (matches!(v.kind, ExprKind::Str(_)) && rows[k].path.is_some())
        {
            Binding::Expr(vt)
        } else {
            Binding::Chip(vt)
        };
        for (from, out) in wired {
            edges.push(Edge {
                from,
                out,
                to: 0,
                input: k,
            });
        }
    }
    rows
}

/// Make `node` an expression node (#85): one row per term of the value of
/// `s`, in source order ([`crate::args::terms`], #179): each use of a name
/// that resolves to a node (`source`) is a row wired to it, even a second
/// use of the same name (#180), and each literal operand of its operator
/// tree a value row (#94). A value row is labelled by its place (`#1` first,
/// `#2` second, …, #187), so wiring or unwiring a row renames no other, and
/// the label never clashes with a name the node reads.
fn expr_node(
    node: &mut Node,
    s: &Stmt,
    text: &dyn Fn(Span) -> String,
    blocks: &HashMap<&str, &BlockInfo>,
    edges: &mut Vec<Edge>,
    source: &mut Resolve<'_>,
) {
    node.op = "expression".into();
    let outputs = |b: &str| {
        blocks
            .get(b)
            .map(|b| b.outputs.iter().map(|o| o.name.clone()).collect())
            .unwrap_or_default()
    };
    let mut rows = Vec::new();
    for (at, term) in crate::args::terms(&s.value, &outputs).iter().enumerate() {
        let port = match *term {
            crate::args::Term::Read { name, output, .. } => {
                let Some((from, out)) = source(name, output) else {
                    continue;
                };
                let label = output.map_or(name.to_string(), |o| format!("{name}.{o}"));
                let mut port = Port::new(label, None);
                port.binding = Binding::Wire;
                edges.push(Edge {
                    from,
                    out,
                    to: 0,
                    input: node.inputs.len(),
                });
                port
            }
            crate::args::Term::Lit(_, op) => {
                let mut port = Port::new(
                    crate::args::operand_label(node.inputs.len()),
                    crate::args::operand_type(op.lit),
                );
                // A number under a unary minus shows its sign (#171).
                let value = text(op.lit.span);
                port.binding = Binding::Expr(if op.signed() {
                    format!("-{}", value.trim())
                } else {
                    value
                });
                port
            }
        };
        node.inputs.push(port);
        rows.push(at);
    }
    node.form = Form::Expr(rows);
}

/// The node of implicit value `name`: one consumer's own (`instance`, #94,
/// #108), or a transient one (`None`, #97).
fn implicit_node(name: &str, ty: Type, instance: Option<crate::instances::Instance>) -> Node {
    Node {
        name: name.into(),
        kind: None,
        stmt: None,
        span: Span::default(),
        op: String::new(),
        form: Form::Compact,
        inputs: Vec::new(),
        outputs: vec![Port::new(name, Some(ty))],
        deps: Vec::new(),
        layer: 0,
        row: 0,
        error: false,
        collapsed: false,
        broken: None,
        swatches: Vec::new(),
        doc: None,
        tint: None,
        instance,
        transient: None,
        pass: None,
        multipass: Vec::new(),
        out: None,
    }
}

/// A transient `uv` / `texel` node (#97): see [`Node::transient`].
pub fn transient_node(name: &str, id: u32) -> Node {
    let ty = IMPLICIT
        .iter()
        .find(|(n, _)| *n == name)
        .map_or(Type::Vec2, |(_, t)| *t);
    Node {
        transient: Some(id),
        ..implicit_node(name, ty, None)
    }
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
    // The statement being built: the implicit values it has its own nodes
    // of (#94), and those nodes once made.
    let own: RefCell<Vec<(&'static str, (f64, f64))>> = RefCell::new(Vec::new());
    let here: RefCell<HashMap<&'static str, usize>> = RefCell::new(HashMap::new());
    // The node and output port that `name` (or `name.output`) refers to,
    // adding an implicit node on first use: the statement's own instance
    // (#108: there is no shared node), at its `#[uv]` offset or, without
    // one, at the default offset.
    let source = |nodes: &mut Vec<Node>,
                  by_name: &HashMap<String, usize>,
                  name: &str,
                  output: Option<&str>|
     -> Option<(usize, usize)> {
        if let Some(&(iname, ty)) = IMPLICIT.iter().find(|(n, _)| *n == name) {
            let mut make = |instance: Option<crate::instances::Instance>| {
                nodes.push(implicit_node(iname, ty, instance));
                nodes.len() - 1
            };
            let offset = own.borrow().iter().find(|(n, _)| *n == iname).map(|o| o.1);
            let (nx, ny) = crate::instances::NEW_OFFSET;
            let ((dx, dy), auto) = match offset {
                Some(o) => (o, false),
                // Below the statement's other implicit nodes, so `uv` and
                // `tau` without offsets do not sit on top of each other.
                None => {
                    let below = here.borrow().len() as f64 * f64::from(DUPLICATE_STEP);
                    ((nx as f64, ny as f64 + below), true)
                }
            };
            let i = *here.borrow_mut().entry(iname).or_insert_with(|| {
                make(Some(crate::instances::Instance {
                    owner: usize::MAX,
                    owner_name: String::new(),
                    owner_kind: "",
                    offset: crate::instances::Offset {
                        x: dx as f32,
                        y: dy as f32,
                    },
                    auto,
                }))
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
                form: Form::Compact,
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
                instance: None,
                transient: None,
                pass: None,
                multipass: Vec::new(),
                out: None,
                broken: Some(Broken {
                    kind: e.kind,
                    text: {
                        let r = crate::region::broken_region(src, e);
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
        // A `fn` is a template, not a node (docs/reference/language.md).
        if matches!(s.kind, StmtKind::Set | StmtKind::Fn) {
            continue;
        }
        *own.borrow_mut() = crate::instances::read(s);
        here.borrow_mut().clear();
        let mut node = Node {
            name: s.name.name.clone(),
            kind: Some(s.kind),
            stmt: Some(i),
            span: s.span,
            op: String::new(),
            form: if s.kind == StmtKind::Block {
                Form::Block
            } else {
                Form::Compact
            },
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
            instance: None,
            transient: None,
            pass: None,
            multipass: Vec::new(),
            out: (s.kind == StmtKind::Out).then(|| isoline_lang::outputs::of_stmt(s)),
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
            StmtKind::Let => {
                // A call node (#85): a row per parameter of the callee; any
                // other `let` is an expression node.
                let mut source = |n: &str, o: Option<&str>| source(&mut g.nodes, &by_name, n, o);
                let call = crate::args::call_of(s).and_then(|call| {
                    let ExprKind::Call { func, args, .. } = &call.kind else {
                        return None;
                    };
                    let ps = crate::args::params(file, src, &func.name, args)?;
                    Some((func, args, crate::args::bind(&ps, args)?, ps))
                });
                match call {
                    Some((func, args, slots, ps)) => {
                        node.op = func.name.clone();
                        node.inputs =
                            call_rows(&ps, &slots, args, &text, &blocks, &mut edges, &mut source);
                        node.form = Form::Call {
                            func: func.name.clone(),
                            slots,
                        };
                    }
                    None => expr_node(&mut node, s, &text, &blocks, &mut edges, &mut source),
                }
                node.outputs
                    .push(Port::new(&s.name.name, lets.get(&i).copied()));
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
                // A param's value is a constant: `pi` in it is no wire.
                if kind == StmtKind::Param {
                    names.retain(|(n, _)| implicit_type(n).is_none());
                }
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
        node.swatches = swatches(src, s, &node.inputs, &node.form);
        if s.kind == StmtKind::Pass {
            node.pass = Some(crate::passes::subtitle(src, s, compiled.tile));
        }
        node.multipass = crate::passes::multipass_calls(s);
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
        for &k in here.borrow().values() {
            if let Some(inst) = g.nodes[k].instance.as_mut() {
                inst.owner = me;
                inst.owner_name = s.name.name.clone();
                inst.owner_kind = s.kind.keyword();
            }
        }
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

    // Path rows whose file could not be read (#99).
    for n in &mut g.nodes {
        for p in &mut n.inputs {
            if let Some(t) = p.path_value() {
                p.missing = compiled
                    .images
                    .iter()
                    .any(|im| im.text == t && im.data.is_none());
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

/// What a node computes, shown under it on the canvas. Types come from
/// the graph's ports, so they stay while a parse error keeps the last
/// good graph.
pub fn subtitle(n: &Node) -> String {
    let ty = |p: Option<&Port>| p.and_then(|p| p.ty);
    if let Some(b) = &n.broken {
        return broken_subtitle(b);
    }
    match n.kind {
        // Placed from the palette, not in the text yet (#97).
        None if n.transient.is_some() => crate::instances::TRANSIENT_HINT.into(),
        // A constant shows its value (#177).
        None => match n.name.as_str() {
            "pi" => "π = 3.14159".into(),
            "tau" => "τ = 6.28318".into(),
            _ => "input".into(),
        },
        Some(StmtKind::Param) => {
            ty(n.outputs.first()).map_or("param".into(), |t| format!("param {t}"))
        }
        Some(StmtKind::Out) => ty(n.inputs.first()).map_or("out".into(), |t| format!("out {t}")),
        Some(StmtKind::Block) => String::new(),
        Some(StmtKind::Pass) => n.pass.clone().unwrap_or_else(|| "pass".into()),
        _ if n.op.is_empty() => "let".into(),
        _ => n.op.clone(),
    }
}

/// Identifies a node across recompiles: its name plus its kind, since a `let`
/// and an `out` may share a name.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct NodeKey {
    pub name: String,
    pub kind: &'static str,
}

/// The [`NodeKey::kind`] of an error node (#49).
pub const ERROR_KIND: &str = "error";

/// The key of transient node `id` of implicit value `name` (#97).
pub fn transient_key(name: &str, id: u32) -> NodeKey {
    NodeKey {
        name: format!("{name} ~{id}"),
        kind: "uv",
    }
}

pub fn key(n: &Node) -> NodeKey {
    if let Some(id) = n.transient {
        return transient_key(&n.name, id);
    }
    // An implicit value's own node of one consumer (#94): keyed by its owner,
    // so it is selected and placed by itself.
    if let Some(inst) = &n.instance {
        return NodeKey {
            name: format!("{}@{} {}", n.name, inst.owner_kind, inst.owner_name),
            kind: "uv",
        };
    }
    NodeKey {
        name: n.name.clone(),
        kind: if n.broken.is_some() {
            ERROR_KIND
        } else {
            n.kind.map_or("uv", StmtKind::keyword)
        },
    }
}

/// What feeds wire `e`: its source's name, or `block.output`.
pub fn source_label(nodes: &[Node], e: &Edge) -> String {
    let s = &nodes[e.from];
    match s.outputs.get(e.out) {
        Some(o) if s.is_block() => format!("{}.{}", s.name, o.name),
        _ => s.name.clone(),
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use isoline_lang::ast::File;

    fn compile(src: &str) -> Compiled {
        crate::doc::compile_at(src, 16)
    }

    fn graph(src: &str) -> Graph {
        build(src, &compile(src))
    }

    #[test]
    fn path_rows() {
        let src = "let a = image(\"art/rock.png\")
out o = a
";
        let c = crate::refactor::compile(src);
        let g = build(src, &c);
        let row = |g: &Graph| g.nodes.iter().find(|n| n.name == "a").unwrap().inputs[0].clone();
        let p = row(&g);
        assert_eq!(p.path, Some(isoline_lang::builtins::IMAGE_EXTS));
        assert_eq!(p.binding, Binding::Expr("\"art/rock.png\"".into()));
        assert_eq!(p.path_value().as_deref(), Some("art/rock.png"));
        assert!(!p.missing);
        // Without the file (no image reader here): red.
        assert!(row(&graph(src)).missing);
        // A new path: one edit that compiles and stays formatted.
        let new = isoline_lang::paths::literal("C:/x/y.exr");
        let t = crate::args::set_value(src, &c.file, 0, 0, &new).unwrap();
        assert_eq!(
            t,
            "let a = image(\"C:/x/y.exr\")
out o = a
"
        );
        assert!(!crate::refactor::compile(&t).has_errors());
        assert_eq!(unquote(r#""a\"b\\c""#).as_deref(), Some(r#"a"b\c"#));
    }

    /// The `uv` node of consumer `owner` (#108: each has its own).
    fn own_uv(g: &Graph, owner: usize) -> usize {
        g.nodes
            .iter()
            .position(|n| n.name == "uv" && n.instance.as_ref().is_some_and(|i| i.owner == owner))
            .unwrap_or_else(|| panic!("no uv node of {}", g.nodes[owner].name))
    }

    fn find<'a>(g: &'a Graph, name: &str, kind: Option<StmtKind>) -> (usize, &'a Node) {
        let i = g
            .nodes
            .iter()
            .position(|n| n.name == name && n.kind == kind)
            .unwrap_or_else(|| panic!("no node {name} {kind:?}"));
        (i, &g.nodes[i])
    }

    /// A graph with passes (docs/design/passes.md) builds; a `pass` item is a
    /// node with its grid as subtitle, and a node calling a multi-pass
    /// builtin lists it (docs/design/passes.md, #79).
    #[test]
    fn pass_items_are_nodes() {
        let src = include_str!("../../../examples/blur.isoline");
        let c = compile(src);
        assert!(!c.has_errors(), "{:?}", c.diagnostics);
        assert!(c.has_passes());
        let g = build(src, &c);
        for name in ["mask", "soft_x", "soft"] {
            let (_, n) = find(&g, name, Some(StmtKind::Pass));
            assert!(subtitle(n).starts_with("pass "), "{}", subtitle(n));
        }
        find(&g, "height", Some(StmtKind::Out));
    }

    pub use crate::fixtures::BLOCKS;

    #[test]
    fn block_graph_kinds_ports_and_edges() {
        let c = compile(BLOCKS);
        assert!(!c.has_errors(), "{:?}", c.diagnostics);
        let g = build(BLOCKS, &c);
        let (_, uvn) = find(&g, "uv", None);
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
        // Operators make expression nodes (#85), a row per name read.
        assert_eq!(wn.op, "expression");
        let (lit, ln) = find(&g, "lit", Some(StmtKind::Let));
        let rows: Vec<&str> = ln.inputs.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(rows, ["terrain.height", "uv", "warp"]);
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
            e(own_uv(&g, sh), 0, sh, 2),
            e(own_uv(&g, warp), 0, warp, 0),
            e(t, 0, lit, 0),
            e(own_uv(&g, lit), 0, lit, 1),
            e(warp, 0, lit, 2),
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
        // All but the broken `warp`'s own uv node (#108).
        assert_eq!(g.nodes.len(), good.nodes.len() - 1);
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
        let mut uv: Option<usize>;
        for (i, s) in file.stmts.iter().enumerate() {
            if s.kind == StmtKind::Set {
                continue;
            }
            let mut deps = Vec::new();
            // Each statement has its own uv node (#108).
            uv = None;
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
            let old = legacy(&c.file);
            assert_eq!(g.nodes.len(), old.len(), "{name}");
            for (n, (oname, kind, stmt, op, deps, layer, row)) in g.nodes.iter().zip(old) {
                assert_eq!(
                    (&n.name, n.kind, n.stmt, &n.deps, n.layer, n.row),
                    (&oname, kind, stmt, &deps, layer, row),
                    "{name}"
                );
                // A `let` is a call node named by its function, or an
                // expression node (#85); the rest keep their operation.
                match &n.form {
                    Form::Call { func, .. } => assert_eq!((func, &n.op), (&op, &op)),
                    Form::Expr(_) => assert_eq!(n.op, "expression"),
                    _ => assert_eq!(n.op, op),
                }
            }
            // Every dependency comes in as an edge; a call node may take
            // one source in two rows.
            for (i, n) in g.nodes.iter().enumerate() {
                let mut from: Vec<usize> = Vec::new();
                for e in g.edges.iter().filter(|e| e.to == i) {
                    assert!(e.input < n.inputs.len().max(1), "{name}: {}", n.name);
                    if !from.contains(&e.from) {
                        from.push(e.from);
                    }
                }
                assert_eq!(from, n.deps, "{name}: {}", n.name);
            }
            assert!(g.edges.iter().all(|e| e.out == 0));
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

    pub use crate::fixtures::FNS;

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

    // ---- call and expression nodes (#85) ----

    const CALLS: &str = "\
param k = 3
let cells = worley(uv, freq=4)
let add = fbm(uv)
let height = mix(cells, 1.0, add)
let soft = cells |> smoothstep(0.0, 0.6)
let chain = cells |> smoothstep(0.0, 0.6) |> invert
let n = fbm(uv + 0.5, freq=k, basis=simplex)
let d = add % 5.0 + 7.0
out o = height + soft + chain + n + d
";

    fn names(ps: &[Port]) -> Vec<&str> {
        ps.iter().map(|p| p.name.as_str()).collect()
    }

    #[test]
    fn call_nodes_have_a_row_per_parameter() {
        let c = compile(CALLS);
        assert!(!c.has_errors(), "{:?}", c.diagnostics);
        let g = build(CALLS, &c);
        let (cells, _) = find(&g, "cells", Some(StmtKind::Let));
        let (add, _) = find(&g, "add", Some(StmtKind::Let));
        let (k, _) = find(&g, "k", Some(StmtKind::Param));
        let into = |to: usize, input: usize| -> Vec<usize> {
            g.edges
                .iter()
                .filter(|e| e.to == to && e.input == input)
                .map(|e| e.from)
                .collect()
        };
        // `mix(cells, 1.0, add)`: a, b, t; wires and a value.
        let (h, hn) = find(&g, "height", Some(StmtKind::Let));
        assert_eq!(hn.op, "mix");
        assert!(matches!(&hn.form, Form::Call { func, .. } if func == "mix"));
        assert_eq!(names(&hn.inputs), ["a", "b", "t"]);
        assert_eq!(hn.inputs[0].binding, Binding::Wire);
        assert_eq!(hn.inputs[1].binding, Binding::Expr("1.0".into()));
        assert_eq!(hn.inputs[2].binding, Binding::Wire);
        assert_eq!(
            (into(h, 0), into(h, 1), into(h, 2)),
            (vec![cells], vec![], vec![add])
        );
        assert!(hn.has_rows() && hn.per_port());
        // A pipe: the piped value is the first parameter.
        let (s, sn) = find(&g, "soft", Some(StmtKind::Let));
        assert_eq!(names(&sn.inputs), ["x", "e0", "e1"]);
        assert_eq!(into(s, 0), vec![cells]);
        assert_eq!(sn.inputs[2].binding, Binding::Expr("0.6".into()));
        // Every parameter shows: omitted ones with their default.
        let (_, an) = find(&g, "add", Some(StmtKind::Let));
        assert_eq!(an.inputs[0].binding, Binding::Wire);
        assert_eq!(an.inputs[1].name, "freq");
        assert!(matches!(&an.inputs[1].binding, Binding::Default(d) if d == "4"));
        let (nn_i, nn) = find(&g, "n", Some(StmtKind::Let));
        assert_eq!(nn.inputs.len(), an.inputs.len());
        // An expression argument is a chip, wired from what it reads.
        assert_eq!(nn.inputs[0].binding, Binding::Chip("uv + 0.5".into()));
        assert_eq!(into(nn_i, 0), vec![own_uv(&g, nn_i)]);
        assert_eq!(into(nn_i, 1), vec![k]);
        // An enum argument is a value with its choices.
        let basis = nn.inputs.iter().find(|p| p.name == "basis").unwrap();
        assert_eq!(basis.binding, Binding::Expr("simplex".into()));
        assert!(basis.options.contains(&"perlin"));
        // A pipe chain and operators are expressions, subtitled so.
        let (ch, chn) = find(&g, "chain", Some(StmtKind::Let));
        assert_eq!(chn.op, "expression");
        assert_eq!(names(&chn.inputs), ["cells"]);
        assert_eq!(into(ch, 0), vec![cells]);
        assert!(chn.has_rows() && !chn.per_port());
        let (d, dn) = find(&g, "d", Some(StmtKind::Let));
        assert_eq!(dn.op, "expression");
        assert_eq!(dn.form, Form::Expr(vec![0, 1, 2]));
        assert_eq!(names(&dn.inputs), ["add", "#2", "#3"]);
        assert_eq!(into(d, 0), vec![add]);
        // `param` and `out` stay compact.
        let (_, o) = find(&g, "o", Some(StmtKind::Out));
        assert!(!o.has_rows() && o.inputs.len() == 1);
        assert!(!find(&g, "k", Some(StmtKind::Param)).1.has_rows());
    }

    #[test]
    fn fn_calls_are_call_nodes() {
        let g = graph(FNS);
        let (_, shape) = find(&g, "shape", Some(StmtKind::Let));
        assert_eq!(names(&shape.inputs), ["p", "r", "w"]);
        assert_eq!(shape.inputs[0].ty, Some(Type::Vec2));
        assert_eq!(shape.inputs[0].binding, Binding::Chip("tile(uv, 4)".into()));
        assert_eq!(shape.inputs[1].binding, Binding::Expr("0.3".into()));
        assert_eq!(shape.inputs[2].binding, Binding::Default("0.02".into()));
        let (_, m) = find(&g, "m", Some(StmtKind::Let));
        assert_eq!(m.op, "fill");
        assert_eq!(m.inputs[0].binding, Binding::Wire);
    }

    /// #187: a literal row's label is its place, `#k`, which no name can
    /// be: `b = a - 0.4` reads `a` and has a `#2` row, not two `a` rows.
    #[test]
    fn literal_row_labels_never_clash_with_input_names() {
        let g = graph("let a = uv.x\nlet b = a - 0.4\nlet c = b * b + 2.0\nout o = c\n");
        let (_, b) = find(&g, "b", Some(StmtKind::Let));
        assert_eq!(names(&b.inputs), ["a", "#2"]);
        assert_eq!(b.inputs[1].binding, Binding::Expr("0.4".into()));
        let (_, c) = find(&g, "c", Some(StmtKind::Let));
        assert_eq!(names(&c.inputs), ["b", "b", "#3"]);
        for n in &g.nodes {
            let reads: Vec<&str> = n
                .inputs
                .iter()
                .filter(|p| p.binding == Binding::Wire)
                .map(|p| p.name.as_str())
                .collect();
            for p in n.inputs.iter().filter(|p| p.binding != Binding::Wire) {
                assert!(!reads.contains(&p.name.as_str()), "{}.{}", n.name, p.name);
            }
        }
    }

    /// #173: a vector literal argument is a value (a drag field per
    /// component), not a read-only chip; a vector expression stays a chip.
    #[test]
    fn vector_literal_arguments_are_values() {
        let g = graph(
            "let bz = bezier(uv, vec2(0.2, 0.8), vec2(0.5, -0.2), c=vec2(0.8, 0.8))\n\
             let bw = bezier(uv * 2.0, vec2(0.5), vec2(0.1, 0.1), vec2(0.9, 0.9))\nout o = bz + bw\n",
        );
        let (_, bz) = find(&g, "bz", Some(StmtKind::Let));
        assert_eq!(names(&bz.inputs)[..4], ["p", "a", "b", "c"]);
        assert_eq!(bz.inputs[1].binding, Binding::Expr("vec2(0.2, 0.8)".into()));
        assert_eq!(
            bz.inputs[2].binding,
            Binding::Expr("vec2(0.5, -0.2)".into())
        );
        assert_eq!(bz.inputs[3].binding, Binding::Expr("vec2(0.8, 0.8)".into()));
        let (_, bw) = find(&g, "bw", Some(StmtKind::Let));
        assert_eq!(bw.inputs[0].binding, Binding::Chip("uv * 2.0".into()));
        // A splat is not one number per component: it keeps its chip.
        assert_eq!(bw.inputs[1].binding, Binding::Chip("vec2(0.5)".into()));
        assert_eq!(bw.inputs[2].binding, Binding::Expr("vec2(0.1, 0.1)".into()));
    }

    /// #177: a bare `pi` or `tau` is a wire from the reader's own constant
    /// node, showing its value; a constant expression of them is a value
    /// field with no edge; a param's value is never wired.
    #[test]
    fn constants_are_nodes_and_constant_expressions_values() {
        let g = graph(
            "param turn: float = tau / 4 in 0.0..tau
             let a = rotate(uv, pi)
             let b = rotate(uv, tau / 4)
             let c = sin(uv.x * tau)
             out o = a.x + b.x + c + turn
",
        );
        let (a, an) = find(&g, "a", Some(StmtKind::Let));
        assert_eq!(an.inputs[1].binding, Binding::Wire);
        let from = |to: usize, input: usize| -> Vec<&str> {
            g.edges
                .iter()
                .filter(|e| e.to == to && e.input == input)
                .map(|e| g.nodes[e.from].name.as_str())
                .collect()
        };
        assert_eq!(from(a, 1), ["pi"]);
        let pi = g
            .edges
            .iter()
            .find(|e| e.to == a && e.input == 1)
            .unwrap()
            .from;
        assert_eq!(g.nodes[pi].outputs[0].ty, Some(Type::Float));
        assert_eq!(subtitle(&g.nodes[pi]), "π = 3.14159");
        // `uv` and `pi` of one reader, without offsets, do not overlap.
        let at = |name: &str| {
            let e = g
                .edges
                .iter()
                .find(|e| e.to == a && g.nodes[e.from].name == name);
            g.nodes[e.unwrap().from].instance.as_ref().unwrap().offset
        };
        assert_ne!(at("uv"), at("pi"));
        let (b, bn) = find(&g, "b", Some(StmtKind::Let));
        assert_eq!(bn.inputs[1].binding, Binding::Expr("tau / 4".into()));
        assert!(from(b, 1).is_empty());
        // Nor a `tau` node of its own.
        let owned = |name: &str| {
            g.nodes.iter().any(|n| {
                n.name == name
                    && n.instance
                        .as_ref()
                        .is_some_and(|i| g.nodes[i.owner].name == "b")
            })
        };
        assert!(owned("uv") && !owned("tau"));
        // Inside a chip, `tau` is a read like any other.
        let (c, cn) = find(&g, "c", Some(StmtKind::Let));
        assert_eq!(cn.inputs[0].binding, Binding::Chip("uv.x * tau".into()));
        assert_eq!(from(c, 0), ["uv", "tau"]);
        let (turn, _) = find(&g, "turn", Some(StmtKind::Param));
        assert!(g.edges.iter().all(|e| e.to != turn));
    }

    #[test]
    fn colour_arguments_are_widgets_not_strip_swatches() {
        let src = "let a = fbm(uv)\nlet c = mix(#000000, #ff0000, a)\nlet e = a * #00ff00\nout o = c + e\n";
        let g = graph(src);
        let (_, c) = find(&g, "c", Some(StmtKind::Let));
        assert_eq!(c.inputs[0].binding, Binding::Expr("#000000".into()));
        assert!(c.swatches.is_empty(), "{:?}", c.swatches);
        // A colour operand of an expression is a value row (#94); one under
        // a swizzle keeps its strip swatch.
        let (_, e) = find(&g, "e", Some(StmtKind::Let));
        assert!(e.swatches.is_empty(), "{:?}", e.swatches);
        assert_eq!(e.inputs[1].binding, Binding::Expr("#00ff00".into()));
        let g = graph("let e = fbm(uv) * #00ff00.g\nout o = e\n");
        let (_, e) = find(&g, "e", Some(StmtKind::Let));
        assert_eq!(e.swatches.len(), 1);
    }

    /// #98: a colour constructor call is a strip swatch of its node; one
    /// with a wired argument is "per-pixel"; one that is a whole colour
    /// argument is a widget instead.
    #[test]
    fn colour_calls_have_swatches() {
        let src = "let k = fbm(uv)
let c = hsv(0.1, 0.8, 0.9)
let d = rgb8(k * 255, 136, 0)
let m = mix(rgb8(255, 136, 0), #000000, k)
out o = c + d + m
";
        let g = graph(src);
        let (_, c) = find(&g, "c", Some(StmtKind::Let));
        assert_eq!(c.swatches.len(), 1, "{:?}", c.swatches);
        assert!(!c.swatches[0].per_pixel);
        assert_eq!(&src[c.swatches[0].span.range()], "hsv(0.1, 0.8, 0.9)");
        let (_, d) = find(&g, "d", Some(StmtKind::Let));
        assert_eq!(d.swatches.len(), 1);
        assert!(d.swatches[0].per_pixel);
        // A call nested as an argument is a strip swatch (the literal
        // beside it is a row widget).
        let (_, m) = find(&g, "m", Some(StmtKind::Let));
        assert_eq!(m.swatches.len(), 1, "{:?}", m.swatches);
        assert_eq!(&src[m.swatches[0].span.range()], "rgb8(255, 136, 0)");
        assert!(matches!(
            crate::literal::parse("rgb8(255, 136, 0)", Some(Type::Color)),
            Some(crate::literal::Lit::Color(_))
        ));
    }

    #[test]
    fn fns_called_in_a_block_body() {
        let src = "fn half(x: float) -> float = x * 0.5\nblock b(v: float = 1.0) -> o: float {\n    half(v)\n}\nout o = b";
        let g = graph(src);
        let (i, _) = find(&g, "b", Some(StmtKind::Block));
        assert_eq!(called_fns(&g, i), vec![("half", 0)]);
    }
}
