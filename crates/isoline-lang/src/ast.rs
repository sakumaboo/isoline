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
}

impl StmtKind {
    pub fn keyword(self) -> &'static str {
        match self {
            StmtKind::Param => "param",
            StmtKind::Let => "let",
            StmtKind::Out => "out",
            StmtKind::Set => "set",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stmt {
    pub kind: StmtKind,
    pub name: Ident,
    pub ty: Option<Ident>,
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
