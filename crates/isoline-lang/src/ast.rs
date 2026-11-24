//! Abstract syntax tree. Sugar (pipes, method calls) is resolved into calls by
//! the parser, but the original form is recorded so the formatter and the
//! editor can reproduce it.

use crate::diag::Span;

#[derive(Clone, Debug, PartialEq)]
pub struct Ident {
    pub name: String,
    pub span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StmtKind {
    Param,
    Let,
    Out,
    Set,
    /// `block NAME(inputs) -> outputs { body }`; the item is in [`Stmt::block`].
    Block,
    /// `fn NAME(params) -> TYPE = expr` or `{ body }`; the definition is in
    /// [`Stmt::func`] (docs/reference/language.md).
    Fn,
    /// `pass NAME [: TYPE] = expr [with settings]`: a materialised field
    /// (docs/design/passes.md); the settings are in [`Stmt::pass`].
    Pass,
}

impl StmtKind {
    pub fn keyword(self) -> &'static str {
        match self {
            StmtKind::Param => "param",
            StmtKind::Let => "let",
            StmtKind::Out => "out",
            StmtKind::Set => "set",
            StmtKind::Block => "block",
            StmtKind::Fn => "fn",
            StmtKind::Pass => "pass",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stmt {
    pub kind: StmtKind,
    pub name: Ident,
    /// The `: TYPE` annotation (`None` for `set`, `block` and `fn`).
    pub ty: Option<Ident>,
    /// The value after `=`. For a `block` or a `fn` this is a placeholder
    /// ([`ExprKind::Error`], with an empty span at the end of the name): their
    /// code lives in [`Stmt::block`] and [`Stmt::func`].
    pub value: Expr,
    /// `in LO..HI` (params only).
    pub range: Option<(Expr, Expr)>,
    /// The statement itself, from its keyword; attributes are not included.
    pub span: Span,
    /// Attributes from every `#[...]` group above the statement, in source order.
    /// The compiler ignores them; they carry editor metadata (`#[pos(x, y)]`).
    pub attrs: Vec<Attr>,
    /// The span of each `#[...]` group, `#[` to `]`, in source order. Every attr
    /// in `attrs` lies inside exactly one of these.
    pub attr_groups: Vec<Span>,
    /// The header and body of a `block` item (`Some` exactly when
    /// `kind == StmtKind::Block`).
    pub block: Option<Box<Block>>,
    /// The definition of a `fn` item (`Some` exactly when
    /// `kind == StmtKind::Fn`).
    pub func: Option<Box<FnDef>>,
    /// The `with` settings of a `pass` item (`Some` exactly when
    /// `kind == StmtKind::Pass`).
    pub pass: Option<Box<PassSettings>>,
}

impl Stmt {
    /// From the first `#[` to the last `]`, if the statement has attributes.
    pub fn attrs_span(&self) -> Option<Span> {
        Some(self.attr_groups.first()?.to(*self.attr_groups.last()?))
    }

    /// The statement including its attributes.
    pub fn full_span(&self) -> Span {
        self.attrs_span().map_or(self.span, |a| a.to(self.span))
    }

    /// The first attribute called `name`.
    pub fn attr(&self, name: &str) -> Option<&Attr> {
        self.attrs.iter().find(|a| a.name.name == name)
    }

    /// The text of the last `#[doc("…")]`, if it is well-formed.
    pub fn doc(&self) -> Option<&str> {
        match self
            .attrs
            .iter()
            .rev()
            .find(|a| a.name.name == "doc")?
            .args
            .as_slice()
        {
            [AttrArg::Str(t, _)] => Some(t),
            _ => None,
        }
    }
}

/// A `block` item (docs/reference/language.md). Every piece keeps its exact span, so
/// the editor can rewrite a header, a binding, the body or a single `let` by span.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub inputs: Vec<BlockInput>,
    /// From `(` to `)` of the input list.
    pub inputs_span: Span,
    /// The `->` token.
    pub arrow: Span,
    pub outputs: Vec<BlockOutput>,
    /// The output list after `->`, including its parentheses if written.
    pub outputs_span: Span,
    /// Whether the outputs were written in parentheses (`-> (m: float)`).
    pub outputs_parens: bool,
    /// From `block` to the end of the output list (the `{` is not included).
    pub header: Span,
    /// From `{` to `}`.
    pub body: Span,
    /// The body's `let`s, in order (`kind == StmtKind::Let`, no attributes).
    pub lets: Vec<Stmt>,
    pub tail: Tail,
}

impl Block {
    /// The output called `name`.
    pub fn output(&self, name: &str) -> Option<&BlockOutput> {
        self.outputs.iter().find(|o| o.name.name == name)
    }
}

/// `name [: type] [= binding]`.
#[derive(Clone, Debug, PartialEq)]
pub struct BlockInput {
    pub name: Ident,
    pub ty: Option<Ident>,
    /// `None` for an unconnected input (a checker error, E0220).
    pub binding: Option<Expr>,
    /// From the name to the end of the binding (or type, or name).
    pub span: Span,
}

/// `name [: type]` after `->`.
#[derive(Clone, Debug, PartialEq)]
pub struct BlockOutput {
    pub name: Ident,
    pub ty: Option<Ident>,
    pub span: Span,
}

/// The body's last expression.
#[derive(Clone, Debug, PartialEq)]
pub struct Tail {
    pub kind: TailKind,
    /// The whole tail; for a named tail, `(` to `)`.
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TailKind {
    /// A plain expression (single-output blocks).
    Expr(Expr),
    /// `(height: h, mask: m)`.
    Named(Vec<TailEntry>),
    /// Missing or unparsable (after a parse error).
    Error,
}

/// `name: value` in a named tail.
#[derive(Clone, Debug, PartialEq)]
pub struct TailEntry {
    pub name: Ident,
    pub value: Expr,
    /// From the name to the end of the value.
    pub span: Span,
}

/// A `fn` item (docs/reference/language.md): a reusable function, inlined at each call.
#[derive(Clone, Debug, PartialEq)]
pub struct FnDef {
    pub params: Vec<FnParam>,
    /// From `(` to `)` of the parameter list.
    pub params_span: Span,
    /// The `->` token.
    pub arrow: Span,
    /// The return type after `->`.
    pub ret: Ident,
    /// From `fn` to the end of the return type.
    pub header: Span,
    /// From `{` to `}` for the block-body form; `None` for `= expr`.
    pub body: Option<Span>,
    /// The body's `let`s, in order (always empty for `= expr`).
    pub lets: Vec<Stmt>,
    /// The result: the expression after `=`, or the body's last expression.
    pub tail: Tail,
}

impl FnDef {
    /// The parameter called `name`.
    pub fn param(&self, name: &str) -> Option<&FnParam> {
        self.params.iter().find(|p| p.name.name == name)
    }

    /// `fn name(p: vec2, r: float = 0.5) -> sdf`, with each default copied
    /// from `src` (whitespace collapsed).
    pub fn signature(&self, name: &str, src: &str) -> String {
        let params: Vec<String> = self
            .params
            .iter()
            .map(|p| {
                let mut s = p.name.name.clone();
                if let Some(t) = &p.ty {
                    s.push_str(": ");
                    s.push_str(&t.name);
                }
                if let Some(d) = &p.default {
                    let text = src.get(d.span.range()).unwrap_or("");
                    s.push_str(" = ");
                    s.push_str(&text.split_whitespace().collect::<Vec<_>>().join(" "));
                }
                s
            })
            .collect();
        format!("fn {name}({}) -> {}", params.join(", "), self.ret.name)
    }
}

/// `name: type [= default]` in a `fn`'s parameter list. The type is
/// optional only so that the checker can report a missing one (E0221).
#[derive(Clone, Debug, PartialEq)]
pub struct FnParam {
    pub name: Ident,
    pub ty: Option<Ident>,
    pub default: Option<Expr>,
    /// From the name to the end of the default (or type, or name).
    pub span: Span,
}

/// The settings of a `pass` item (docs/design/passes.md):
/// `with res=512, addr=clamp`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PassSettings {
    /// The `with` keyword, if the item has settings.
    pub with: Option<Span>,
    /// Each `name=value`, in source order.
    pub settings: Vec<PassSetting>,
}

impl PassSettings {
    /// The last setting called `name` (a repeated one is an error).
    pub fn get(&self, name: &str) -> Option<&PassSetting> {
        self.settings.iter().rev().find(|s| s.name.name == name)
    }
}

/// `name=value` after `with`. The value is an expression; the words `auto`,
/// `wrap` and `clamp` are names ([`ExprKind::Name`]) that the checker reads.
#[derive(Clone, Debug, PartialEq)]
pub struct PassSetting {
    pub name: Ident,
    pub value: Expr,
    /// From the name to the end of the value.
    pub span: Span,
}

/// One attribute, `name` or `name(arg, ...)`.
#[derive(Clone, Debug, PartialEq)]
pub struct Attr {
    pub name: Ident,
    pub args: Vec<AttrArg>,
    /// From the name to the closing `)` (or just the name).
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum AttrArg {
    Expr(Expr),
    /// A string literal: the unescaped value, and the span including the quotes.
    Str(String, Span),
}

impl AttrArg {
    pub fn span(&self) -> Span {
        match self {
            AttrArg::Expr(e) => e.span,
            AttrArg::Str(_, s) => *s,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct File {
    pub stmts: Vec<Stmt>,
    /// Spans of `// comments`, in source order.
    pub comments: Vec<Span>,
    /// One entry per top-level piece of text the parser could not read as a
    /// statement, in source order (docs/reference/language.md). Empty when the file
    /// has no parse error. Together with `stmts` these cover every token.
    pub errors: Vec<ErrorItem>,
    /// Recovery may have read the wrong pieces as statements: a block body
    /// that is never closed took in a top-level `let`, or a `{` that is never
    /// closed hid the statements after it. `stmts` and `errors` are a best
    /// effort; a tool should not edit the file through them.
    pub unrecovered: bool,
}

/// A top-level statement that failed to parse: from its first `#[` (or its
/// first token) to the last token before the parser resumed.
#[derive(Clone, Debug, PartialEq)]
pub struct ErrorItem {
    /// The broken text, attributes included.
    pub span: Span,
    /// Its error, as an index into the parse's diagnostics (and so into
    /// `Compiled::diagnostics`, which start with them). The error's primary
    /// span may lie just past [`ErrorItem::span`], on the token that could not
    /// continue it (often the next statement's keyword).
    pub diagnostic: usize,
    /// The statement's keyword, if it starts with one.
    pub kind: Option<StmtKind>,
    /// The name after the keyword, if there is one.
    pub name: Option<Ident>,
    /// Its attributes, when every `#[...]` group parsed (empty otherwise), so
    /// `#[pos]` still places it.
    pub attrs: Vec<Attr>,
    /// The span of each attribute group, as in [`Stmt::attr_groups`].
    pub attr_groups: Vec<Span>,
    /// The number of statements before it: it lies between `stmts[at - 1]`
    /// and `stmts[at]`.
    pub at: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

impl BinaryOp {
    pub fn symbol(self) -> &'static str {
        match self {
            BinaryOp::Add => "+",
            BinaryOp::Sub => "-",
            BinaryOp::Mul => "*",
            BinaryOp::Div => "/",
            BinaryOp::Rem => "%",
        }
    }

    pub fn precedence(self) -> u8 {
        match self {
            BinaryOp::Add | BinaryOp::Sub => 1,
            BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem => 2,
        }
    }
}

/// How a call was written in the source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallStyle {
    /// `f(a, b)`
    Plain,
    /// `a |> f(b)` or `a |> f` (`parens` false); the receiver is `args[0]`.
    Pipe { parens: bool },
    /// `a.f(b)` or `a.f`; the receiver is `args[0]`.
    Method { parens: bool },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Arg {
    pub name: Option<Ident>,
    pub value: Expr,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ExprKind {
    Number {
        value: f64,
        is_int: bool,
    },
    /// Colour literal, already converted to linear RGBA.
    Color([f32; 4]),
    /// String literal (unescaped), only as a whole call argument: the path
    /// of `image("rock.png")` (docs/design/compiler.md).
    Str(String),
    Name(Ident),
    Call {
        func: Ident,
        args: Vec<Arg>,
        style: CallStyle,
    },
    Neg(Box<Expr>),
    Binary {
        op: BinaryOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    Swizzle {
        base: Box<Expr>,
        comps: Ident,
    },
    /// `[t0: v0, t1: v1, ...]`
    Stops(Vec<(Expr, Expr)>),
    Paren(Box<Expr>),
    /// Placeholder after a parse error.
    Error,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

impl Expr {
    /// Visit this expression and all sub-expressions, pre-order.
    pub fn walk(&self, f: &mut impl FnMut(&Expr)) {
        f(self);
        match &self.kind {
            ExprKind::Call { args, .. } => args.iter().for_each(|a| a.value.walk(f)),
            ExprKind::Neg(e) | ExprKind::Paren(e) => e.walk(f),
            ExprKind::Swizzle { base, .. } => base.walk(f),
            ExprKind::Binary { lhs, rhs, .. } => {
                lhs.walk(f);
                rhs.walk(f);
            }
            ExprKind::Stops(s) => s.iter().for_each(|(a, b)| {
                a.walk(f);
                b.walk(f);
            }),
            _ => {}
        }
    }
}

/// Is `s` a swizzle (1–4 components drawn entirely from `xyzw` or from `rgba`)?
pub fn is_swizzle(s: &str) -> bool {
    (1..=4).contains(&s.len())
        && (s.chars().all(|c| "xyzw".contains(c)) || s.chars().all(|c| "rgba".contains(c)))
}
