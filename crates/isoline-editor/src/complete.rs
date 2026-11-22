//! INSERT-mode autocompletion and signature hints (#57, docs/DESIGN.md
//! §14.3), for the code pane and the node editor.
//!
//! Typing an identifier opens a popup under the cursor listing what may go
//! there, ranked with the add-node palette's fuzzy scorer
//! ([`crate::palette::score`]); Ctrl+Space opens it on demand. Inside a
//! builtin call's parentheses a signature hint shows its parameters with the
//! current one highlighted.
//!
//! The pure parts live here and work on the whole file's text and a byte
//! offset (the node editor maps its cursor to the file first):
//!
//! - [`site`] classifies the cursor ([`Ctx`]): the start of a statement, an
//!   expression, after `NAME.`, after `#[`, or nowhere to complete (a
//!   number, a comment, the name a statement defines, …), plus the call
//!   whose parentheses hold it ([`Call`]). It reads tokens, not the AST, so
//!   it works while the statement being typed does not parse.
//! - [`candidates`] lists what is in scope there: builtins, implicit values,
//!   and the params, lets, blocks and block outputs (`b.out`) defined
//!   before the statement (the AST of the current text, typed from the last
//!   [`Compiled`]); inside a block body only its inputs and lets, builtins
//!   and implicit values (the closed scope, E0214); inside a `fn` (#68) its
//!   parameters and body lets; the `fn`s defined above, wherever builtins
//!   are listed; keywords at the start of a statement; attribute names after
//!   `#[`; a call's argument names (`freq=`) where an argument starts.
//!   [`rank`] filters and orders them.
//! - [`insert`] is the text an accepted entry writes: a builtin becomes
//!   `name(` and its required arguments, as the palette writes them
//!   ([`crate::palette::args`]), with the first one selected.
//! - [`hint`] is the signature hint (of a builtin or a `fn`); [`tip`] the
//!   help tooltip (#40) of the
//!   selected entry; [`next_open`] whether the popup is open after a frame's
//!   typing.

use std::ops::Range;

use isoline_lang::Compiled;
use isoline_lang::ast::{File, FnDef, StmtKind};
use isoline_lang::builtins::{self, Builtin, Dflt};
use isoline_lang::lexer::{Tok, Token, lex};

use crate::graph::Graph;

/// What may be completed at the cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ctx {
    /// Nothing: inside a number, colour, string or comment, the name a
    /// statement or block port defines, a type annotation, an attribute's
    /// arguments, or right after a complete operand.
    None,
    /// The start of a statement: keywords at the top level; in a block body
    /// `let` and the body's names (its last line is the output).
    Statement,
    /// An expression.
    Expr,
    /// After `NAME.`: the outputs of block `NAME`, else a builtin called as a
    /// method. Empty after anything but a plain name.
    Member(String),
    /// After `#[` or a `,` between attributes: attribute names.
    Attr,
}

/// The builtin call whose parentheses hold the cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    pub name: String,
    /// The argument the cursor is in. A method's receiver (`x.f(`) and a
    /// pipe's left side (`x |> f(`) count as the first argument.
    pub arg: usize,
    /// The argument's `NAME=`, when it is written by name.
    pub named: Option<String>,
    /// Every argument name written in the call so far.
    pub given: Vec<String>,
    /// The word starts an argument, where `NAME=` may go.
    pub arg_start: bool,
}

/// The cursor, classified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Site {
    pub ctx: Ctx,
    /// The identifier the cursor is in or just after: accepting replaces it
    /// as a whole.
    pub word: Range<usize>,
    /// The cursor.
    pub at: usize,
    /// The word follows `.` or `|>`: a builtin takes its first argument
    /// from there.
    pub receiver: bool,
    /// A `(` follows the word: a builtin is written by its name alone.
    pub paren_after: bool,
    /// The `{` of the block or `fn` body the cursor is in.
    pub body: Option<usize>,
    /// The `fn` keyword of the `fn` whose scope the cursor is in (its
    /// defaults or its body, in either form).
    pub func: Option<usize>,
    pub call: Option<Call>,
}

impl Site {
    /// The part of the word before the cursor: what the list is filtered by.
    pub fn prefix<'a>(&self, text: &'a str) -> &'a str {
        &text[self.word.start..self.at]
    }
}

pub fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The text of token `t`.
fn tok_text<'a>(text: &'a str, t: &Token) -> &'a str {
    text.get(t.span.range()).unwrap_or("")
}

/// An unclosed bracket, while scanning the tokens before the cursor.
struct Open {
    tok: Tok,
    /// Its index in the token list.
    idx: usize,
    /// Commas directly inside it so far.
    commas: usize,
    /// The index of the first token of its current element.
    elem: usize,
    /// `NAME=` argument names directly inside it.
    given: Vec<String>,
}

/// Classify byte `at` of `text` (the whole file).
pub fn site(text: &str, at: usize) -> Site {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    let back: usize = text[..at]
        .chars()
        .rev()
        .take_while(|&c| is_ident(c))
        .map(char::len_utf8)
        .sum();
    let fwd: usize = text[at..]
        .chars()
        .take_while(|&c| is_ident(c))
        .map(char::len_utf8)
        .sum();
    let (start, end) = (at - back, at + fwd);
    let mut site = Site {
        ctx: Ctx::None,
        word: start..end,
        at,
        receiver: false,
        paren_after: text[end..].starts_with('('),
        body: None,
        func: None,
        call: None,
    };
    // A number (`0.5`, `12`) or a colour (`#ff8800`): nothing to complete,
    // but a call around it still gets its signature hint.
    let literal =
        text[start..end].starts_with(|c: char| c.is_ascii_digit()) || text[..start].ends_with('#');
    let lexed = lex(text);
    let inside = |s: &isoline_lang::Span, open_end: bool| {
        (s.start as usize) < at && (at < s.end as usize || (open_end && at == s.end as usize))
    };
    if lexed.comments.iter().any(|c| inside(c, true)) {
        return site;
    }
    if lexed
        .tokens
        .iter()
        .any(|t| t.tok == Tok::Str && inside(&t.span, false))
    {
        return site;
    }
    let prev: Vec<&Token> = lexed
        .tokens
        .iter()
        .filter(|t| t.tok != Tok::Eof && t.span.end as usize <= start)
        .collect();
    // The `fn`s of the file, by name, for call hints.
    let fns: Vec<&str> = lexed
        .tokens
        .windows(2)
        .filter(|w| w[0].tok == Tok::Fn && w[1].tok == Tok::Ident)
        .map(|w| tok_text(text, &w[1]))
        .collect();
    let mut stack: Vec<Open> = Vec::new();
    // The last statement keyword at the top level: the item being written.
    let mut item: Option<usize> = None;
    for (i, t) in prev.iter().enumerate() {
        if stack.is_empty() && t.tok.is_stmt_keyword() {
            item = Some(i);
        }
        match t.tok {
            Tok::LParen | Tok::LBracket | Tok::LBrace | Tok::HashBracket => stack.push(Open {
                tok: t.tok,
                idx: i,
                commas: 0,
                elem: i + 1,
                given: Vec::new(),
            }),
            Tok::RParen | Tok::RBracket | Tok::RBrace => {
                stack.pop();
            }
            Tok::Comma => {
                if let Some(o) = stack.last_mut() {
                    o.commas += 1;
                    o.elem = i + 1;
                }
            }
            Tok::Eq => {
                if let Some(o) = stack.last_mut()
                    && o.tok == Tok::LParen
                    && i == o.elem + 1
                    && prev[o.elem].tok == Tok::Ident
                {
                    o.given.push(tok_text(text, prev[o.elem]).to_string());
                }
            }
            _ => {}
        }
    }
    let last = prev.last().map(|t| t.tok);
    let tok_at = |k: usize| prev.get(k).map(|t| t.tok);
    site.body = stack
        .iter()
        .rev()
        .find(|o| o.tok == Tok::LBrace)
        .map(|o| prev[o.idx].span.start as usize);
    site.func = item
        .filter(|&i| prev[i].tok == Tok::Fn)
        .map(|i| prev[i].span.start as usize);
    // Attribute groups: names after `#[` or `,`; their arguments are not
    // names.
    if stack.iter().any(|o| o.tok == Tok::HashBracket) {
        let top = stack.last().map(|o| o.tok);
        if top == Some(Tok::HashBracket) && matches!(last, Some(Tok::HashBracket | Tok::Comma)) {
            site.ctx = Ctx::Attr;
        }
        return site;
    }
    let top = stack.last();
    let directly_in = |o: &Open| top.is_some_and(|t| t.idx == o.idx);
    // The innermost parentheses: a call, a block's input list, or its
    // output list.
    if let Some(o) = stack.iter().rev().find(|o| o.tok == Tok::LParen) {
        let i = o.idx;
        let before = i.checked_sub(1).and_then(tok_at);
        let before2 = i.checked_sub(2).and_then(tok_at);
        let header = before == Some(Tok::Ident) && matches!(before2, Some(Tok::Block | Tok::Fn));
        if before == Some(Tok::Arrow) && directly_in(o) {
            // `-> (height: float, …`: output names and types.
            return site;
        }
        if header {
            // Input names and types are being written; bindings (after `=`)
            // are expressions in the enclosing scope.
            if directly_in(o) && matches!(last, Some(Tok::LParen | Tok::Comma | Tok::Colon)) {
                return site;
            }
        } else if before == Some(Tok::Ident) {
            let name = tok_text(text, prev[i - 1]);
            if !builtins::lookup(name).is_empty() || fns.contains(&name) {
                let receiver = matches!(before2, Some(Tok::Dot | Tok::Pipe));
                let named = (tok_at(o.elem) == Some(Tok::Ident)
                    && tok_at(o.elem + 1) == Some(Tok::Eq))
                .then(|| tok_text(text, prev[o.elem]).to_string());
                site.call = Some(Call {
                    name: name.to_string(),
                    arg: o.commas + usize::from(receiver),
                    named,
                    given: o.given.clone(),
                    arg_start: directly_in(o) && matches!(last, Some(Tok::LParen | Tok::Comma)),
                });
            }
        }
    }
    site.receiver = matches!(last, Some(Tok::Dot | Tok::Pipe));
    // A new statement starts on a line of its own, outside any parentheses
    // or brackets, after a complete one.
    let line = text[..start].rsplit('\n').next().unwrap_or("");
    let line_start = line.trim().is_empty();
    let at_top = top.is_none_or(|o| o.tok == Tok::LBrace);
    let statement = line_start && at_top;
    site.ctx = match last {
        None => Ctx::Statement,
        Some(Tok::Dot) => {
            let n = prev.len();
            let base = (n >= 2 && prev[n - 2].tok == Tok::Ident)
                .then(|| prev[n - 2])
                .filter(|_| n < 3 || prev[n - 3].tok != Tok::Dot)
                .map_or("", |t| tok_text(text, t));
            Ctx::Member(base.to_string())
        }
        Some(Tok::Param | Tok::Let | Tok::Out | Tok::Set | Tok::Block | Tok::Fn | Tok::Arrow) => {
            Ctx::None
        }
        Some(Tok::Colon) => {
            // A type annotation, except a gradient stop's value or a
            // tuple's entry (`(height: h, coast: c)`).
            let tuple = |o: &Open| {
                o.tok == Tok::LParen
                    && !matches!(
                        o.idx.checked_sub(1).and_then(tok_at),
                        Some(Tok::Ident | Tok::Arrow)
                    )
            };
            if top.is_some_and(|o| o.tok == Tok::LBracket || tuple(o)) {
                Ctx::Expr
            } else {
                Ctx::None
            }
        }
        Some(
            Tok::Ident
            | Tok::Int
            | Tok::Float
            | Tok::Color
            | Tok::Str
            | Tok::RParen
            | Tok::RBracket
            | Tok::RBrace,
        ) => {
            if statement {
                Ctx::Statement
            } else {
                Ctx::None
            }
        }
        Some(Tok::LBrace) if statement => Ctx::Statement,
        Some(_) => Ctx::Expr,
    };
    if literal {
        site.ctx = Ctx::None;
    }
    site
}

/// What an entry is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    /// A call's argument name (`freq=`).
    Argument,
    /// A block input, inside its body.
    Input,
    /// A `fn`'s parameter, inside the `fn`.
    Parameter,
    Let,
    Param,
    Block,
    /// A block output (`terrain.height`).
    Output,
    /// `uv`, `texel`, `pi`, `tau`.
    Implicit,
    /// A `fn` of the file (#68).
    Fn,
    Builtin,
    Keyword,
    Attribute,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Argument => "argument",
            Kind::Input => "input",
            Kind::Parameter => "parameter",
            Kind::Let => "let",
            Kind::Param => "param",
            Kind::Block => "block",
            Kind::Output => "output",
            Kind::Implicit => "implicit",
            Kind::Fn => "fn",
            Kind::Builtin => "builtin",
            Kind::Keyword => "keyword",
            Kind::Attribute => "attribute",
        }
    }
}

/// One completion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cand {
    /// What is shown and matched: `fbm`, `terrain.height`, `freq=`.
    pub name: String,
    pub kind: Kind,
    /// Its type (a builtin's result), or empty when unknown.
    pub ty: String,
    /// The block of an input or output; the builtin of an argument.
    pub of: Option<String>,
    /// For a `fn`: the arguments accepting it writes (required ones, as
    /// placeholders) and whether its first parameter is a required one, which
    /// a receiver (`x.f(`, `x |> f(`) fills.
    pub call: Option<(Vec<String>, bool)>,
}

impl Cand {
    fn new(name: impl Into<String>, kind: Kind, ty: impl Into<String>) -> Cand {
        Cand {
            name: name.into(),
            kind,
            ty: ty.into(),
            of: None,
            call: None,
        }
    }

    fn of(mut self, of: &str) -> Cand {
        self.of = Some(of.to_string());
        self
    }
}

pub const IMPLICIT: [(&str, &str); 4] = [
    ("uv", "vec2"),
    ("texel", "vec2"),
    ("pi", "float"),
    ("tau", "float"),
];

/// Statement keywords, at the top level.
pub const KEYWORDS: [(&str, &str); 6] = [
    (
        "param",
        "param NAME[: TYPE] = VALUE [in LO..HI]: a tweakable constant",
    ),
    ("let", "let NAME[: TYPE] = EXPR: a named sub-expression"),
    ("out", "out NAME[: TYPE] = EXPR: an output texture"),
    ("set", "set NAME = EXPR: a graph setting (tile, seed)"),
    (
        "block",
        "block NAME(IN = EXPR, …) -> OUT { BODY }: one node with inputs and outputs",
    ),
    (
        "fn",
        "fn NAME(P: TYPE, …) -> TYPE = EXPR: a reusable function, called like a builtin",
    ),
];

/// The attributes (docs/DESIGN.md §5.7.1): name, what it inserts, help.
pub const ATTRS: [(&str, &str, &str); 5] = [
    (
        "pos",
        "pos(0, 0)",
        "pos(x, y)\nThe node's position on the canvas, in canvas units.",
    ),
    (
        "preview",
        "preview",
        "preview, preview(name)\nShow a live thumbnail under the node (of output `name`).",
    ),
    (
        "collapsed",
        "collapsed",
        "collapsed\nDraw the node folded to its header.",
    ),
    (
        "color",
        "color(#ffb000)",
        "color(#hex)\nTint the node's stripe and header.",
    ),
    (
        "doc",
        "doc(\"\")",
        "doc(\"…\")\nA description, shown in the node's help tooltip.",
    ),
];

/// A builtin's result type, as its signature writes it.
fn result(b: &Builtin) -> String {
    b.signature()
        .rsplit_once(") -> ")
        .map_or(String::new(), |(_, r)| r.to_string())
}

/// Every builtin name once, in catalogue order.
fn builtin_cands() -> Vec<Cand> {
    let mut seen: Vec<&str> = Vec::new();
    let mut out = Vec::new();
    for name in builtins::names() {
        if seen.contains(&name) {
            continue;
        }
        seen.push(name);
        if let Some(b) = builtins::lookup(name).first() {
            out.push(Cand::new(name, Kind::Builtin, result(b)));
        }
    }
    out
}

fn implicit_cands() -> Vec<Cand> {
    IMPLICIT
        .iter()
        .map(|(n, t)| Cand::new(*n, Kind::Implicit, *t))
        .collect()
}

/// `t` as text, or empty.
fn ty(t: Option<isoline_core::Type>) -> String {
    t.map_or(String::new(), |t| t.to_string())
}

/// The top-level names defined before byte `before`: params, lets, blocks
/// and each block output, from `file` (the current text) typed from
/// `compiled` (the last compile), by name. Broken statements (#49) count
/// by their name, untyped.
fn top_level(text: &str, file: &File, compiled: &Compiled, before: usize) -> Vec<Cand> {
    // Items that end before the cursor's line: the one being written (a
    // broken `let lit =`, say) is not in scope yet.
    let done = |end: u32| {
        let end = end as usize;
        end <= before && text.get(end..before).is_some_and(|t| t.contains('\n'))
    };
    let param_ty = |name: &str| {
        ty(compiled
            .params
            .iter()
            .find(|p| p.name == name)
            .map(|p| p.ty))
    };
    let let_ty = |name: &str| {
        ty(compiled
            .let_types
            .iter()
            .find(|(i, _)| {
                compiled.file.stmts.get(*i).is_some_and(|s| {
                    matches!(s.kind, StmtKind::Let | StmtKind::Pass) && s.name.name == name
                })
            })
            .map(|(_, t)| *t))
    };
    let mut items: Vec<(usize, Vec<Cand>)> = Vec::new();
    for s in file.stmts.iter().filter(|s| done(s.span.end)) {
        let name = s.name.name.as_str();
        let cands = match s.kind {
            StmtKind::Param => vec![Cand::new(name, Kind::Param, param_ty(name))],
            // A pass reads like a `let` (docs/DESIGN.md §19.2).
            StmtKind::Let | StmtKind::Pass => vec![Cand::new(name, Kind::Let, let_ty(name))],
            StmtKind::Block => {
                let info = compiled.blocks.iter().find(|b| b.name == name);
                let outs: Vec<(String, String)> = match info {
                    Some(b) => b
                        .outputs
                        .iter()
                        .map(|o| (o.name.clone(), ty(o.ty)))
                        .collect(),
                    None => s.block.as_ref().map_or(Vec::new(), |b| {
                        b.outputs
                            .iter()
                            .map(|o| (o.name.name.clone(), String::new()))
                            .collect()
                    }),
                };
                let own = match outs.as_slice() {
                    [(_, t)] => t.clone(),
                    _ => String::new(),
                };
                let mut v = vec![Cand::new(name, Kind::Block, own)];
                v.extend(
                    outs.into_iter()
                        .map(|(o, t)| Cand::new(format!("{name}.{o}"), Kind::Output, t).of(name)),
                );
                v
            }
            // `fn`s are listed wherever builtins are ([`fn_cands`]).
            StmtKind::Out | StmtKind::Set | StmtKind::Fn => continue,
        };
        items.push((s.span.start as usize, cands));
    }
    for e in file.errors.iter().filter(|e| done(e.span.end)) {
        let (Some(kind), Some(name)) = (e.kind, &e.name) else {
            continue;
        };
        let k = match kind {
            StmtKind::Param => Kind::Param,
            StmtKind::Let => Kind::Let,
            StmtKind::Block => Kind::Block,
            _ => continue,
        };
        items.push((
            e.span.start as usize,
            vec![Cand::new(name.name.clone(), k, "")],
        ));
    }
    items.sort_by_key(|(at, _)| *at);
    items.into_iter().flat_map(|(_, c)| c).collect()
}

/// The `fn`s of `file` defined before byte `before` (ended on an earlier
/// line), with their result types and the arguments accepting one writes.
fn fn_cands(text: &str, file: &File, before: usize) -> Vec<Cand> {
    file.stmts
        .iter()
        .filter(|s| {
            let end = s.span.end as usize;
            s.kind == StmtKind::Fn
                && end <= before
                && text.get(end..before).is_some_and(|t| t.contains('\n'))
        })
        .filter_map(|s| {
            let f = s.func.as_deref()?;
            let mut c = Cand::new(s.name.name.as_str(), Kind::Fn, f.ret.name.as_str());
            let first = f.params.first().is_some_and(|p| p.default.is_none());
            c.call = Some((crate::palette::fn_args(f, None), first));
            Some(c)
        })
        .collect()
}

/// The names inside the `fn` whose keyword is at byte `kw`, at byte
/// `before`: its parameters (typed from the header), then, in a `{ }` body
/// opening at `open`, the body's lets so far. Read from the tokens.
fn fn_names(text: &str, kw: usize, open: Option<usize>, before: usize) -> Vec<Cand> {
    let tokens = lex(text).tokens;
    let Some(k0) = tokens
        .iter()
        .position(|t| t.tok == Tok::Fn && t.span.start as usize == kw)
    else {
        return Vec::new();
    };
    let func = tokens
        .get(k0 + 1)
        .filter(|t| t.tok == Tok::Ident)
        .map_or("", |t| tok_text(text, t));
    let mut out = Vec::new();
    let mut depth = 0;
    for k in k0 + 2..tokens.len() {
        match tokens[k].tok {
            Tok::LParen | Tok::LBracket => depth += 1,
            Tok::RParen | Tok::RBracket => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            Tok::Ident if depth == 1 && matches!(tokens[k - 1].tok, Tok::LParen | Tok::Comma) => {
                let name = tok_text(text, &tokens[k]);
                let t = match (tokens.get(k + 1), tokens.get(k + 2)) {
                    (Some(c), Some(t)) if c.tok == Tok::Colon && t.tok == Tok::Ident => {
                        tok_text(text, t)
                    }
                    _ => "",
                };
                out.push(Cand::new(name, Kind::Parameter, t).of(func));
            }
            Tok::Eof => break,
            _ => {}
        }
    }
    if let Some(open) = open
        && let Some(lb) = tokens
            .iter()
            .position(|t| t.tok == Tok::LBrace && t.span.start as usize == open)
    {
        out.extend(body_lets(text, &tokens, lb, before, func));
    }
    out
}

/// The names a block body sees at byte `before`, for the body whose `{` is
/// at byte `open`: the block's inputs and the body's lets so far. Read from
/// the tokens, so a body that does not parse yet still has them; input types
/// come from `compiled`.
fn body_names(text: &str, compiled: &Compiled, open: usize, before: usize) -> Vec<Cand> {
    let tokens = lex(text).tokens;
    let Some(lb) = tokens
        .iter()
        .position(|t| t.tok == Tok::LBrace && t.span.start as usize == open)
    else {
        return Vec::new();
    };
    let Some(kw) = tokens[..lb].iter().rposition(|t| t.tok == Tok::Block) else {
        return Vec::new();
    };
    let block = tokens
        .get(kw + 1)
        .filter(|t| t.tok == Tok::Ident)
        .map_or("", |t| tok_text(text, t));
    let info = compiled.blocks.iter().find(|b| b.name == block);
    let mut out = Vec::new();
    // Inputs: the names directly inside the first `( … )` after the name.
    let mut depth = 0;
    for k in kw + 2..lb {
        match tokens[k].tok {
            Tok::LParen | Tok::LBracket => depth += 1,
            Tok::RParen | Tok::RBracket => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            Tok::Ident if depth == 1 && matches!(tokens[k - 1].tok, Tok::LParen | Tok::Comma) => {
                let name = tok_text(text, &tokens[k]);
                let t = info
                    .and_then(|b| b.inputs.iter().find(|i| i.name == name))
                    .and_then(|i| i.ty);
                out.push(Cand::new(name, Kind::Input, ty(t)).of(block));
            }
            _ => {}
        }
    }
    out.extend(body_lets(text, &tokens, lb, before, block));
    out
}

/// The lets of the body whose `{` is token `lb`, directly inside its
/// braces, before byte `before`. A let is in scope once a line break ends it
/// (outside any brackets): not in its own value.
fn body_lets(text: &str, tokens: &[Token], lb: usize, before: usize, owner: &str) -> Vec<Cand> {
    let mut out = Vec::new();
    let block = owner;
    let mut depth = 0;
    let mut pending: Option<Cand> = None;
    let mut last_end = tokens[lb].span.end as usize;
    let ends = |from: usize, to: usize, depth: i32| {
        depth == 0 && text.get(from..to).is_some_and(|t| t.contains('\n'))
    };
    for k in lb + 1..tokens.len() {
        let t = &tokens[k];
        let start = (t.span.start as usize).min(before);
        if ends(last_end, start, depth) {
            out.extend(pending.take());
        }
        if t.span.end as usize > before {
            break;
        }
        last_end = t.span.end as usize;
        match t.tok {
            Tok::LParen | Tok::LBracket | Tok::LBrace => depth += 1,
            Tok::RParen | Tok::RBracket => depth -= 1,
            Tok::RBrace if depth == 0 => break,
            Tok::RBrace => depth -= 1,
            Tok::Let if depth == 0 => {
                pending = tokens
                    .get(k + 1)
                    .filter(|n| n.tok == Tok::Ident)
                    .map(|n| Cand::new(tok_text(text, n), Kind::Let, "").of(block));
            }
            _ => {}
        }
    }
    if ends(last_end, before, depth) {
        out.extend(pending);
    }
    out
}

/// The `fn` called `name` in `file`.
fn user_fn<'f>(file: &'f File, name: &str) -> Option<&'f FnDef> {
    file.stmts
        .iter()
        .find(|s| s.kind == StmtKind::Fn && s.name.name == name)?
        .func
        .as_deref()
}

/// A call's argument names (`freq=`) not written yet, after the arguments
/// given positionally: a builtin's, or a `fn`'s of `file`.
fn argument_cands(call: &Call, file: &File) -> Vec<Cand> {
    let positional = call.arg.saturating_sub(call.given.len());
    let mut out: Vec<Cand> = Vec::new();
    if builtins::lookup(&call.name).is_empty()
        && let Some(f) = user_fn(file, &call.name)
    {
        for (j, p) in f.params.iter().enumerate() {
            let n = &p.name.name;
            if j < positional || call.given.iter().any(|g| g == n) {
                continue;
            }
            let t = p.ty.as_ref().map_or("", |t| t.name.as_str());
            out.push(Cand::new(format!("{n}="), Kind::Argument, t).of(&call.name));
        }
        return out;
    }
    for b in builtins::lookup(&call.name) {
        for (j, p) in b.params.iter().enumerate() {
            let name = format!("{}=", p.name);
            if j < positional
                || call.given.iter().any(|g| g == p.name)
                || out.iter().any(|c| c.name == name)
            {
                continue;
            }
            let t = isoline_lang::check::kind_name(p.kind);
            out.push(Cand::new(name, Kind::Argument, t).of(b.name));
        }
    }
    out
}

/// Everything that may go at `site`, unfiltered. `file` is the parse of
/// `text`, the current text; `compiled` the last compile, for types.
pub fn candidates(site: &Site, text: &str, file: &File, compiled: &Compiled) -> Vec<Cand> {
    let before = site.word.start;
    let names = || match (site.func, site.body) {
        (Some(kw), body) => fn_names(text, kw, body, before),
        (None, Some(open)) => body_names(text, compiled, open, before),
        (None, None) => top_level(text, file, compiled, before),
    };
    let fns = || fn_cands(text, file, before);
    match &site.ctx {
        Ctx::None => Vec::new(),
        Ctx::Attr => ATTRS
            .iter()
            .map(|(n, _, _)| Cand::new(*n, Kind::Attribute, ""))
            .collect(),
        Ctx::Member(base) => {
            let outs: Vec<Cand> = if site.body.is_none() && !base.is_empty() {
                top_level(text, file, compiled, before)
                    .into_iter()
                    .filter(|c| c.kind == Kind::Output && c.of.as_deref() == Some(base))
                    .map(|c| Cand {
                        name: c.name[base.len() + 1..].to_string(),
                        ..c
                    })
                    .collect()
            } else {
                Vec::new()
            };
            if outs.is_empty() {
                let mut v = fns();
                v.extend(builtin_cands());
                v
            } else {
                outs
            }
        }
        Ctx::Statement => match site.body {
            None => KEYWORDS
                .iter()
                .map(|(k, _)| Cand::new(*k, Kind::Keyword, ""))
                .collect(),
            Some(_) => {
                let mut v = vec![Cand::new("let", Kind::Keyword, "")];
                v.extend(names());
                v.extend(implicit_cands());
                v.extend(fns());
                v.extend(builtin_cands());
                v
            }
        },
        Ctx::Expr => {
            let mut v = match &site.call {
                Some(c) if c.arg_start => argument_cands(c, file),
                _ => Vec::new(),
            };
            v.extend(names());
            v.extend(implicit_cands());
            v.extend(fns());
            v.extend(builtin_cands());
            v
        }
    }
}

/// The candidates matching `prefix`, best first: by the palette's fuzzy
/// score, then in list order (arguments, names in scope, implicit values,
/// builtins, keywords). An empty prefix keeps the list order.
pub fn rank(cands: Vec<Cand>, prefix: &str) -> Vec<Cand> {
    let mut hits: Vec<(i32, usize, Cand)> = cands
        .into_iter()
        .enumerate()
        .filter_map(|(i, c)| {
            let key = c.name.trim_end_matches('=');
            crate::palette::score(prefix, key).map(|s| (s, i, c))
        })
        .collect();
    if !prefix.is_empty() {
        hits.sort_by_key(|(s, i, _)| (std::cmp::Reverse(*s), *i));
    }
    hits.into_iter().map(|(_, _, c)| c).collect()
}

/// What accepting an entry writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Insert {
    /// The bytes replaced: the whole word.
    pub range: Range<usize>,
    pub text: String,
    /// The selection after it, relative to the start of `text`: the first
    /// placeholder argument, or an empty range where the cursor goes.
    pub select: Range<usize>,
}

impl Insert {
    /// `text` with the insertion applied, and the selection (bytes).
    pub fn apply(&self, text: &str) -> (String, Range<usize>) {
        let mut out = String::with_capacity(text.len() + self.text.len());
        out.push_str(&text[..self.range.start]);
        out.push_str(&self.text);
        out.push_str(&text[self.range.end..]);
        let at = self.range.start;
        (out, at + self.select.start..at + self.select.end)
    }

    /// Whether it changes nothing: the word already reads so, with nothing
    /// to add.
    pub fn is_noop(&self, text: &str) -> bool {
        text.get(self.range.clone()) == Some(self.text.as_str())
    }
}

/// The call text an accepted builtin writes: `name(` and its required
/// arguments as placeholders, as the palette's [`crate::palette::args`]
/// writes them (positionally, up to the last required one), then `)`. With
/// a `receiver` the first argument comes from before the `.` or `|>`.
/// Returns the text and the range of its first argument (or the cursor
/// between the parentheses).
pub fn call_text(b: &Builtin, receiver: bool) -> (String, Range<usize>) {
    let skip = usize::from(receiver);
    let last = b
        .params
        .iter()
        .enumerate()
        .skip(skip)
        .rfind(|(_, p)| p.default == Dflt::Required)
        .map(|(j, _)| j);
    let args: Vec<String> = match last {
        Some(last) => crate::palette::args(b, None)[skip..=last]
            .iter()
            .map(|(a, _)| a.clone())
            .collect(),
        None => Vec::new(),
    };
    let head = format!("{}(", b.name);
    let text = format!("{head}{})", args.join(", "));
    let first = args.first().map_or(0, String::len);
    (text, head.len()..head.len() + first)
}

/// What accepting `c` at `site` writes.
pub fn insert(c: &Cand, site: &Site) -> Insert {
    let range = site.word.clone();
    let plain = |t: &str| Insert {
        range: range.clone(),
        text: t.to_string(),
        select: t.len()..t.len(),
    };
    match c.kind {
        Kind::Builtin if !site.paren_after => match builtins::lookup(&c.name).first() {
            Some(b) => {
                let (text, select) = call_text(b, site.receiver);
                Insert {
                    range,
                    text,
                    select,
                }
            }
            None => plain(&c.name),
        },
        Kind::Fn if !site.paren_after => match &c.call {
            Some((args, first)) => {
                let skip = usize::from(site.receiver && *first);
                let args = &args[skip.min(args.len())..];
                let head = format!("{}(", c.name);
                let text = format!("{head}{})", args.join(", "));
                let first = args.first().map_or(0, String::len);
                Insert {
                    range,
                    text,
                    select: head.len()..head.len() + first,
                }
            }
            None => plain(&c.name),
        },
        Kind::Keyword => plain(&format!("{} ", c.name)),
        Kind::Attribute => {
            let (_, text, _) = ATTRS
                .iter()
                .find(|(n, _, _)| *n == c.name)
                .copied()
                .unwrap_or(("", &c.name, ""));
            // The argument is selected (`0, 0`, `#ffb000`), or the cursor
            // goes between the quotes.
            let select = match (text.find('('), text.rfind(')')) {
                (Some(a), Some(_)) if text[a..].starts_with("(\"") => a + 2..a + 2,
                (Some(a), Some(b)) => a + 1..b,
                _ => text.len()..text.len(),
            };
            Insert {
                range,
                text: text.to_string(),
                select,
            }
        }
        _ => plain(&c.name),
    }
}

/// The signature hint for `call`: one line per overload, as segments, each
/// with whether it is the current parameter (the named one, else the one
/// at the argument's position). A `fn` of `file` (parsed from `src`) has
/// one line.
pub fn hint(call: &Call, file: &File, src: &str) -> Vec<Vec<(String, bool)>> {
    let sigs: Vec<(String, Vec<String>)> = match builtins::lookup(&call.name).as_slice() {
        [] => user_fn(file, &call.name)
            .map(|f| {
                let names = f.params.iter().map(|p| p.name.name.clone()).collect();
                (f.signature(&call.name, src), names)
            })
            .into_iter()
            .collect(),
        bs => bs
            .iter()
            .map(|b| {
                let names = b.params.iter().map(|p| p.name.to_string()).collect();
                (b.signature(), names)
            })
            .collect(),
    };
    sigs.into_iter()
        .map(|(sig, names)| {
            let (Some(open), Some(close)) = (sig.find('('), sig.rfind(") -> ")) else {
                return vec![(sig, false)];
            };
            let mut line = vec![(sig[..=open].to_string(), false)];
            let params = &sig[open + 1..close];
            let parts: Vec<&str> = if params.is_empty() {
                Vec::new()
            } else {
                params.split(", ").collect()
            };
            for (j, p) in parts.iter().enumerate() {
                if j > 0 {
                    line.push((", ".into(), false));
                }
                let current = match &call.named {
                    Some(n) => names.get(j).is_some_and(|q| q == n),
                    None => j == call.arg,
                };
                line.push((p.to_string(), current));
            }
            line.push((sig[close..].to_string(), false));
            line
        })
        .collect()
}

/// The help tooltip (#40) of entry `c`: a builtin's signature and doc, a
/// node's, an implicit value's, an input or output's type and block, an
/// argument's parameter, or what a keyword or attribute is. `g`, `file` and
/// `src` are the last compile's graph, parse and text.
pub fn tip(c: &Cand, g: &Graph, file: &File, src: &str) -> Option<String> {
    let node = |name: &str| {
        let i = g.nodes.iter().position(|n| {
            n.name == name
                && matches!(
                    n.kind,
                    Some(StmtKind::Param | StmtKind::Let | StmtKind::Block)
                )
        })?;
        crate::help::node(g, i, file, src)
    };
    let typed = if c.ty.is_empty() {
        String::new()
    } else {
        format!(": {}", c.ty)
    };
    match c.kind {
        Kind::Builtin => crate::help::builtin(&c.name),
        Kind::Fn => crate::help::user_fn(file, src, &c.name),
        Kind::Parameter => Some(format!(
            "{}{typed}\nparameter of fn {}",
            c.name,
            c.of.as_deref().unwrap_or("")
        )),
        Kind::Implicit => crate::help::implicit(&c.name),
        Kind::Param | Kind::Let | Kind::Block if c.of.is_none() => {
            node(&c.name).or_else(|| Some(format!("{} {}{typed}", c.kind.label(), c.name)))
        }
        Kind::Let => Some(format!(
            "let {}\nlocal to block {}",
            c.name,
            c.of.as_deref().unwrap_or("")
        )),
        Kind::Input => Some(format!(
            "{}{typed}\ninput of block {}",
            c.name,
            c.of.as_deref().unwrap_or("")
        )),
        Kind::Output => {
            let name = c.name.rsplit('.').next().unwrap_or(&c.name);
            Some(format!(
                "{name}{typed}\noutput of block {}",
                c.of.as_deref().unwrap_or("")
            ))
        }
        Kind::Argument if builtins::lookup(c.of.as_deref()?).is_empty() => {
            let f = c.of.as_deref()?;
            let name = c.name.trim_end_matches('=');
            let sig = crate::help::user_fn(file, src, f)?;
            let param = sig
                .split_once('(')?
                .1
                .rsplit_once(") -> ")?
                .0
                .split(',')
                .map(str::trim)
                .find(|p| p.split(':').next() == Some(name))?
                .to_string();
            Some(format!("{param}\nargument of fn {f}"))
        }
        Kind::Argument => {
            let b = c.of.as_deref()?;
            let name = c.name.trim_end_matches('=');
            let sig = builtins::lookup(b).first()?.signature();
            let param = sig
                .split(['(', ')'])
                .nth(1)?
                .split(", ")
                .find(|p| p.split(':').next() == Some(name))?
                .to_string();
            let doc = builtins::lookup(b).first().map_or("", |b| b.doc);
            Some(format!("{param}\nargument of {b}\n\n{doc}"))
        }
        Kind::Keyword => KEYWORDS
            .iter()
            .find(|(k, _)| *k == c.name)
            .map(|(_, d)| d.to_string()),
        Kind::Attribute => ATTRS
            .iter()
            .find(|(n, _, _)| *n == c.name)
            .map(|(_, _, d)| d.to_string()),
        Kind::Param | Kind::Block => None,
    }
}

/// What one frame's typing in the field did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Typed {
    /// Nothing changed.
    Nothing,
    /// Identifier characters were typed.
    Ident,
    /// The last character typed was this one, not part of an identifier
    /// (`.`, `[`, a space, `(`).
    Other(char),
    /// Text was deleted (Backspace, Delete).
    Deleted,
    /// The cursor moved or text was selected, without typing.
    Moved,
}

/// Whether the popup is open after a frame: typing an identifier opens it,
/// as does `.` after a block's name (its outputs) and `#[`; any other
/// character, or moving the cursor away, closes it; deleting keeps it while
/// the word is not empty (or it was opened with Ctrl+Space). `cands` are
/// the entries matching at the cursor now.
pub fn next_open(open: bool, explicit: bool, typed: Typed, site: &Site, cands: &[Cand]) -> bool {
    if site.ctx == Ctx::None || cands.is_empty() {
        return false;
    }
    let word_empty = site.word.start == site.at;
    match typed {
        Typed::Nothing => open,
        Typed::Ident => true,
        // After a block's name, not after any value (every builtin).
        Typed::Other('.') => cands[0].kind == Kind::Output,
        Typed::Other('[') => site.ctx == Ctx::Attr,
        Typed::Other(_) => false,
        Typed::Deleted => open && (explicit || !word_empty),
        Typed::Moved => false,
    }
}

/// What this frame's input did to the field, for [`next_open`]: `events`
/// are the frame's input after the popup took its keys; `changed` whether
/// the field's text changed, `shrank` whether it got shorter, `moved`
/// whether the cursor moved.
pub fn typed(events: &[egui::Event], changed: bool, shrank: bool, moved: bool) -> Typed {
    if !changed {
        return if moved { Typed::Moved } else { Typed::Nothing };
    }
    let text: String = events
        .iter()
        .filter_map(|e| match e {
            egui::Event::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    if events.iter().any(|e| matches!(e, egui::Event::Paste(_))) {
        return Typed::Other(' ');
    }
    match text.chars().last() {
        Some(_) if text.chars().all(is_ident) => Typed::Ident,
        Some(c) => Typed::Other(c),
        None if shrank => Typed::Deleted,
        // Enter or Tab: a newline or an indent.
        None => Typed::Other('\n'),
    }
}

/// The field's event filter (#57): it keeps Tab and the arrows, and, while
/// the popup is open, Esc, which then closes the popup instead of taking
/// the keyboard away (INSERT stays).
pub fn filter(open: bool) -> egui::EventFilter {
    egui::EventFilter {
        tab: true,
        horizontal_arrows: true,
        vertical_arrows: true,
        escape: open,
    }
}

/// The rows the list shows before it scrolls.
const ROWS: usize = 10;

/// The popup between frames. Its state is not part of the undo history.
#[derive(Default)]
pub struct Popup {
    /// The text field it belongs to; another one taking the keyboard
    /// closes it.
    owner: Option<egui::Id>,
    open: bool,
    /// Opened with Ctrl+Space: deleting the whole word keeps it open.
    explicit: bool,
    /// Ctrl+Space was pressed: open at the next look.
    request: bool,
    selected: usize,
    /// The prefix the selection belongs to; a new one selects the best
    /// match again.
    word: String,
    /// The selection moved by key: scroll it into view.
    scroll: bool,
    /// The text, cursor, site and matches last looked at.
    cache: Option<(String, usize, Site, Vec<Cand>)>,
}

impl Popup {
    /// Whether it is open on the field `id`.
    pub fn is_open(&self, id: egui::Id) -> bool {
        self.open && self.owner == Some(id)
    }

    pub fn close(&mut self) {
        self.open = false;
        self.explicit = false;
        self.request = false;
    }

    /// Follow the field that has the keyboard: another one closes it.
    fn own(&mut self, id: egui::Id) {
        if self.owner != Some(id) {
            self.close();
            self.owner = Some(id);
        }
    }

    /// The site at byte `at` of `text` (the file) and its matches, best
    /// first. `compiled` is the last compile, for types.
    pub fn look(&mut self, text: &str, at: usize, compiled: &Compiled) -> (Site, Vec<Cand>) {
        if let Some((t, a, s, l)) = &self.cache
            && *a == at
            && t == text
        {
            return (s.clone(), l.clone());
        }
        let s = site(text, at);
        let list = if s.ctx == Ctx::None {
            Vec::new()
        } else {
            let file = isoline_lang::parser::parse(text).file;
            rank(candidates(&s, text, &file, compiled), s.prefix(text))
        };
        self.cache = Some((text.to_string(), at, s.clone(), list.clone()));
        (s, list)
    }

    /// The popup's keys, before the field `id` sees them: Ctrl+Space asks
    /// to open it; while it is open ↑ / ↓ move, Esc closes it (INSERT
    /// stays), and Tab or Enter accept the selected entry, returned as the
    /// edit to make with the entry's name. Accepting what is already
    /// written only closes the list, and Enter then types its newline.
    pub fn keys(
        &mut self,
        ctx: &egui::Context,
        id: egui::Id,
        text: &str,
        at: usize,
        compiled: &Compiled,
    ) -> Option<(Insert, String)> {
        use egui::{Key, Modifiers};
        self.own(id);
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Space)) {
            self.request = true;
        }
        if !self.open {
            return None;
        }
        let (site, list) = self.look(text, at, compiled);
        let (down, up, esc) = ctx.input_mut(|i| {
            (
                i.count_and_consume_key(Modifiers::NONE, Key::ArrowDown),
                i.count_and_consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::Escape),
            )
        });
        if esc {
            self.close();
            return None;
        }
        if down + up > 0 {
            let last = list.len().saturating_sub(1);
            self.selected = (self.selected + down).saturating_sub(up).min(last);
            self.scroll = true;
        }
        let (tab, enter) = ctx.input(|i| {
            let plain = |k| {
                i.events.iter().any(|e| {
                    matches!(e, egui::Event::Key { key, pressed: true, modifiers, .. }
                        if *key == k && modifiers.is_none())
                })
            };
            (plain(Key::Tab), plain(Key::Enter))
        });
        if !(tab || enter) {
            return None;
        }
        let c = list.get(self.selected)?;
        let ins = insert(c, &site);
        let noop = ins.is_noop(text);
        self.close();
        if noop && enter {
            return None;
        }
        ctx.input_mut(|i| {
            i.consume_key(Modifiers::NONE, if tab { Key::Tab } else { Key::Enter });
        });
        (!noop).then(|| (ins, c.name.clone()))
    }

    /// After the field `id` ran: open or close the list for what was typed
    /// (see [`next_open`]) at byte `at` of `text`. Returns the site and the
    /// list to show (empty when closed).
    pub fn after(
        &mut self,
        id: egui::Id,
        typed: Typed,
        text: &str,
        at: usize,
        compiled: &Compiled,
    ) -> (Site, Vec<Cand>) {
        self.own(id);
        let (site, list) = self.look(text, at, compiled);
        let request = std::mem::take(&mut self.request);
        self.open = if request {
            self.explicit = true;
            site.ctx != Ctx::None && !list.is_empty()
        } else {
            next_open(self.open, self.explicit, typed, &site, &list)
        };
        if !self.open {
            self.explicit = false;
            return (site, Vec::new());
        }
        let word = site.prefix(text).to_string();
        if word != self.word {
            self.word = word;
            self.selected = 0;
        }
        self.selected = self.selected.min(list.len().saturating_sub(1));
        (site, list)
    }

    /// Draw the list under the caret (`caret`, screen), or above it when
    /// there is no room below, with the selected entry's help tooltip
    /// (`tip`) beside it. Returns whether the list went above.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        caret: egui::Rect,
        list: &[Cand],
        tip: impl Fn(&Cand) -> Option<String>,
    ) -> bool {
        use crate::theme::{ACCENT, BORDER, DIM, PANEL, TEXT, mono};
        use egui::text::{LayoutJob, TextFormat};
        if list.is_empty() {
            return false;
        }
        let row = ctx.fonts_mut(|f| f.row_height(&mono()));
        let height = row * list.len().min(ROWS) as f32 + 12.0;
        let above = caret.bottom() + height > ctx.content_rect().bottom()
            && caret.top() - height > ctx.content_rect().top();
        // Placed by its top-left corner, so the list gets its full height
        // either way.
        let pos = if above {
            caret.left_top() - egui::vec2(0.0, height + 2.0)
        } else {
            caret.left_bottom() + egui::vec2(0.0, 2.0)
        };
        let fmt = |c| TextFormat::simple(mono(), c);
        let w = list
            .iter()
            .map(|c| c.name.chars().count())
            .max()
            .unwrap_or(0)
            .clamp(8, 28);
        let tw = list
            .iter()
            .map(|c| c.ty.chars().count())
            .max()
            .unwrap_or(0)
            .min(14);
        let scroll = std::mem::take(&mut self.scroll);
        let selected = self.selected;
        let area = egui::Area::new(egui::Id::unique("isoline-complete-list"))
            .order(egui::Order::Tooltip)
            .fixed_pos(pos)
            .interactable(false)
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(PANEL)
                    .stroke(egui::Stroke::new(1.0, BORDER))
                    .inner_margin(4.0)
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .max_height(row * ROWS as f32 + 4.0)
                            .min_scrolled_height(row * list.len().min(ROWS) as f32)
                            .auto_shrink([true, true])
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 0.0;
                                for (k, c) in list.iter().enumerate() {
                                    let sel = k == selected;
                                    let mut job = LayoutJob::default();
                                    let name: String = c.name.chars().take(w).collect();
                                    let mark = if sel { "▸" } else { " " };
                                    job.append(
                                        &format!("{mark}{name:<w$} "),
                                        0.0,
                                        fmt(if sel { ACCENT } else { TEXT }),
                                    );
                                    let ty: String = c.ty.chars().take(tw).collect();
                                    job.append(
                                        &format!("{:<9}{ty:<tw$}", c.kind.label()),
                                        0.0,
                                        fmt(DIM),
                                    );
                                    let r = ui.add(
                                        egui::Label::new(job).wrap_mode(egui::TextWrapMode::Extend),
                                    );
                                    if sel && scroll {
                                        r.scroll_to_me(None);
                                    }
                                }
                            });
                    });
            });
        let Some(text) = list.get(selected).and_then(&tip) else {
            return above;
        };
        // Beside the list: on its right, or on its left near the screen's
        // right edge.
        let r = area.response.rect;
        let room = ctx.content_rect().right() - r.right();
        // Level with the list's edge nearest the caret.
        let (right, left) = if above {
            (r.right_bottom(), r.left_bottom())
        } else {
            (r.right_top(), r.left_top())
        };
        let v = if above {
            egui::Align::BOTTOM
        } else {
            egui::Align::TOP
        };
        let (pos, pivot) = if room > 380.0 {
            (
                right + egui::vec2(4.0, 0.0),
                egui::Align2([egui::Align::LEFT, v]),
            )
        } else {
            (
                left - egui::vec2(4.0, 0.0),
                egui::Align2([egui::Align::RIGHT, v]),
            )
        };
        egui::Area::new(egui::Id::unique("isoline-complete-tip"))
            .order(egui::Order::Tooltip)
            .fixed_pos(pos)
            .pivot(pivot)
            .interactable(false)
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(PANEL)
                    .stroke(egui::Stroke::new(1.0, BORDER))
                    .inner_margin(6.0)
                    .show(ui, |ui| {
                        ui.set_max_width(420.0);
                        ui.label(egui::RichText::new(text).font(mono()).color(TEXT));
                    });
            });
        above
    }
}

/// Draw the signature hint of `call` just above the caret (`below`: under
/// it, when the list took the room above): each overload on a line, the
/// current parameter in the accent colour, underlined (the monospace font
/// has no bold face).
pub fn show_hint(
    ctx: &egui::Context,
    caret: egui::Rect,
    call: &Call,
    below: bool,
    (file, src): (&File, &str),
) {
    use crate::theme::{ACCENT, BORDER, PANEL, TEXT, mono};
    use egui::text::{LayoutJob, TextFormat};
    let lines = hint(call, file, src);
    if lines.is_empty() {
        return;
    }
    let mut job = LayoutJob::default();
    for (k, line) in lines.iter().enumerate() {
        if k > 0 {
            job.append("\n", 0.0, TextFormat::simple(mono(), TEXT));
        }
        for (seg, current) in line {
            let mut f = TextFormat::simple(mono(), if *current { ACCENT } else { TEXT });
            if *current {
                f.underline = egui::Stroke::new(1.0, ACCENT);
            }
            job.append(seg, 0.0, f);
        }
    }
    egui::Area::new(egui::Id::unique("isoline-complete-hint"))
        .order(egui::Order::Tooltip)
        .fixed_pos(if below {
            caret.left_bottom() + egui::vec2(0.0, 2.0)
        } else {
            caret.left_top() - egui::vec2(0.0, 2.0)
        })
        .pivot(if below {
            egui::Align2::LEFT_TOP
        } else {
            egui::Align2::LEFT_BOTTOM
        })
        .interactable(false)
        .show(ctx, |ui| {
            egui::Frame::NONE
                .fill(PANEL)
                .stroke(egui::Stroke::new(1.0, BORDER))
                .inner_margin(4.0)
                .show(ui, |ui| {
                    ui.add(egui::Label::new(job).wrap_mode(egui::TextWrapMode::Extend));
                });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCKS: &str = isoline_edit::fixtures::BLOCKS;

    fn compiled(src: &str) -> Compiled {
        crate::doc::compile_at(src, 16)
    }

    /// The site at the `|` in `src` (which is removed).
    fn at(src: &str) -> (String, Site) {
        // Not the `|` of a `|>`.
        let i = src
            .match_indices('|')
            .map(|(i, _)| i)
            .find(|&i| !src[i..].starts_with("|>"))
            .expect("a cursor");
        let text = format!("{}{}", &src[..i], &src[i + 1..]);
        let s = site(&text, i);
        (text, s)
    }

    fn ctx(src: &str) -> Ctx {
        at(src).1.ctx
    }

    /// The candidates at the `|` in `src`, typed from a compile of
    /// `types` (the last good text), matched against the typed prefix.
    fn list(src: &str, types: &str) -> Vec<Cand> {
        let (text, s) = at(src);
        let file = isoline_lang::parser::parse(&text).file;
        rank(
            candidates(&s, &text, &file, &compiled(types)),
            s.prefix(&text),
        )
    }

    fn names(v: &[Cand]) -> Vec<&str> {
        v.iter().map(|c| c.name.as_str()).collect()
    }

    fn find<'a>(v: &'a [Cand], name: &str) -> Option<&'a Cand> {
        v.iter().find(|c| c.name == name)
    }

    #[test]
    fn the_cursor_is_classified() {
        // Statement start, at the top level and in a body.
        assert_eq!(ctx("|"), Ctx::Statement);
        assert_eq!(ctx("param s = 1\nle|"), Ctx::Statement);
        let (_, s) = at("block b(a = 1) -> o {\n    le|\n}\n");
        assert_eq!(s.ctx, Ctx::Statement);
        assert!(s.body.is_some());
        // Expressions.
        let (_, s) = at("let a = fb|");
        assert_eq!(s.ctx, Ctx::Expr);
        assert_eq!(s.word, 8..10);
        assert_eq!(ctx("let a = 1 +\n    fb|"), Ctx::Expr, "a continued line");
        assert_eq!(ctx("let a = uv |> |"), Ctx::Expr);
        assert_eq!(ctx("let a = [0.0: |"), Ctx::Expr, "a stop value");
        // After a dot: the name before it.
        assert_eq!(ctx("let a = terrain.he|"), Ctx::Member("terrain".into()));
        assert_eq!(ctx("let a = terrain.height.|"), Ctx::Member(String::new()));
        // Attribute names, not their arguments.
        assert_eq!(ctx("#[po|"), Ctx::Attr);
        assert_eq!(ctx("#[pos(1, 2), co|"), Ctx::Attr);
        assert_eq!(ctx("#[pos(1|"), Ctx::None);
        assert_eq!(ctx("#[doc(\"fb|\")]"), Ctx::None);
        // Nothing to complete.
        for src in [
            "let fo|",
            "param s|",
            "let a = 0.5|",
            "let a = #ff|",
            "let a = 1 // fb|",
            "let a: fl|",
            "block b(fr|",
            "block b(a: fl|",
            "block b(a = 1) -> (o|",
            "let a = fbm(uv) fb|",
        ] {
            assert_eq!(ctx(src), Ctx::None, "{src}");
        }
        // A block input's binding is an expression.
        assert_eq!(ctx("block b(a = sc|"), Ctx::Expr);
        // The whole identifier is replaced, and a `(` after it is noted.
        let (_, s) = at("let a = f|bm(uv)");
        assert_eq!((s.word, s.paren_after), (8..11, true));
    }

    #[test]
    fn calls_around_the_cursor() {
        let call = |src: &str| at(src).1.call;
        let c = call("let a = fbm(uv, fr|").unwrap();
        assert_eq!((c.name.as_str(), c.arg, c.arg_start), ("fbm", 1, true));
        assert_eq!(c.named, None);
        let c = call("let a = fbm(uv, freq=4, octaves=|").unwrap();
        assert_eq!(c.arg, 2);
        assert_eq!(c.named.as_deref(), Some("octaves"));
        assert_eq!(c.given, ["freq", "octaves"]);
        assert!(!c.arg_start);
        // A number argument still has its call.
        let c = call("let a = fbm(uv, 4|").unwrap();
        assert_eq!(c.arg, 1);
        // Receivers count as the first argument.
        assert_eq!(call("let a = uv |> fbm(|").unwrap().arg, 1);
        assert_eq!(call("let a = f.at(|").unwrap().arg, 1);
        assert!(at("let a = uv.le|").1.receiver);
        // The innermost call, past nested ones.
        let c = call("let a = mix(fbm(uv), length(uv), |").unwrap();
        assert_eq!((c.name.as_str(), c.arg), ("mix", 2));
        assert_eq!(call("let a = mix(fbm(|").unwrap().name, "fbm");
        // Not a call: a block header, a closed call, a non-builtin.
        assert_eq!(call("block b(a = |"), None);
        assert_eq!(call("let a = fbm(uv) + |"), None);
        assert_eq!(call("let a = nope(|"), None);
    }

    #[test]
    fn top_level_scope_is_what_is_defined_before() {
        // Writing `lit`: params, blocks, their outputs and `warp` (typed),
        // not `lit` itself, nor the outs.
        let src = BLOCKS.replace("terrain.height.at(uv + warp)", "|");
        let v = list(&src, BLOCKS);
        assert_eq!(find(&v, "scale").unwrap().kind, Kind::Param);
        assert_eq!(find(&v, "scale").unwrap().ty, "int");
        assert_eq!(find(&v, "sea").unwrap().ty, "float");
        assert_eq!(find(&v, "warp").unwrap().ty, "vec2");
        assert_eq!(find(&v, "terrain").unwrap().kind, Kind::Block);
        let h = find(&v, "terrain.height").unwrap();
        assert_eq!((h.kind, h.ty.as_str()), (Kind::Output, "float"));
        assert_eq!(h.of.as_deref(), Some("terrain"));
        assert_eq!(find(&v, "shade.c").unwrap().ty, "color");
        assert!(find(&v, "lit").is_none() && find(&v, "albedo").is_none());
        // Implicit values and builtins are always there; no keywords.
        for n in ["uv", "texel", "pi", "tau", "fbm", "mix"] {
            assert!(find(&v, n).is_some(), "{n}");
        }
        assert!(v.iter().all(|c| c.kind != Kind::Keyword));
        // Define-before-use: `warp` is not visible in its own value.
        let src = BLOCKS.replace("curl(uv, freq=3) * 0.02", "|");
        let v = list(&src, BLOCKS);
        // (`warp` is also a builtin.)
        assert_eq!(find(&v, "warp").unwrap().kind, Kind::Builtin);
        assert!(find(&v, "lit").is_none());
        assert!(find(&v, "shade.d").is_some());
        // A block's input bindings see the enclosing scope.
        let src = BLOCKS.replace("k: float = sea * 2", "k: float = |");
        let v = list(&src, BLOCKS);
        assert!(find(&v, "sea").is_some() && find(&v, "terrain.coast").is_some());
        assert!(find(&v, "shade").is_none(), "the block itself");
    }

    #[test]
    fn a_body_sees_only_its_inputs_and_lets() {
        // E0214: inside a body, no top-level names.
        let src = BLOCKS.replace("(height: h,", "(height: |");
        let v = list(&src, BLOCKS);
        let inputs: Vec<&str> = v
            .iter()
            .filter(|c| c.kind == Kind::Input)
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(inputs, ["freq", "sea"]);
        assert_eq!(find(&v, "freq").unwrap().ty, "int");
        assert_eq!(find(&v, "h").unwrap().kind, Kind::Let);
        for n in ["scale", "terrain", "terrain.height"] {
            assert!(find(&v, n).is_none(), "{n} is not visible in the body");
        }
        assert_eq!(find(&v, "warp").unwrap().kind, Kind::Builtin);
        assert!(find(&v, "uv").is_some() && find(&v, "ridged").is_some());
        // A let is not in scope in its own value, and the body need not
        // parse: an unclosed call.
        let src = BLOCKS.replace("ridged(uv, freq=freq, octaves=5)", "ridged(|");
        let v = list(&src, BLOCKS);
        assert!(find(&v, "freq").is_some() && find(&v, "h").is_none());
        assert!(find(&v, "octaves=").is_some(), "{:?}", names(&v));
        assert!(find(&v, "scale").is_none());
        // A body's statement start: `let`, the names, no other keyword.
        let src = BLOCKS.replace("    (height: h,", "    |\n    (height: h,");
        let v = list(&src, BLOCKS);
        assert!(find(&v, "let").is_some() && find(&v, "param").is_none());
        assert!(find(&v, "h").is_some());
    }

    #[test]
    fn keywords_attributes_members_and_arguments() {
        let v = list("param a = 1\n|", "param a = 1\n");
        assert_eq!(names(&v), ["param", "let", "out", "set", "block", "fn"]);
        assert_eq!(list("param a = 1\nl|", "")[0].name, "let");
        let v = list("#[|", "");
        assert_eq!(names(&v), ["pos", "preview", "collapsed", "color", "doc"]);
        // A block's outputs after its name and a dot; builtins after
        // anything else (method calls).
        let src = BLOCKS.replace("terrain.height.at(uv + warp)", "terrain.|");
        assert_eq!(names(&list(&src, BLOCKS)), ["height", "coast"]);
        let v = list("let a = uv.le|", "");
        assert!(names(&v[..3]).contains(&"length"), "{:?}", names(&v));
        assert!(v.iter().all(|c| c.kind == Kind::Builtin));
        // Argument names where an argument starts, not given ones, not
        // those filled positionally; first in the list.
        let v = list("let a = fbm(uv, |", "");
        assert_eq!(v[0].name, "freq=");
        assert_eq!(v[0].ty, "float");
        assert!(find(&v, "p=").is_none());
        let v = list("let a = fbm(uv, freq=2, |", "");
        assert!(find(&v, "freq=").is_none() && find(&v, "octaves=").is_some());
        let v = list("let a = fbm(uv, freq=o|", "");
        assert!(
            v.iter().all(|c| c.kind != Kind::Argument),
            "a value, not a name"
        );
    }

    #[test]
    fn ranking_uses_the_palette_scorer() {
        let v = list("let a = fb|", "");
        assert_eq!(v[0].name, "fbm");
        let src = BLOCKS.replace("terrain.height.at(uv + warp)", "terh|");
        assert_eq!(list(&src, BLOCKS)[0].name, "terrain.height");
        assert!(list("let a = zzq|", "").is_empty());
        // An empty prefix keeps scope order: arguments, names, implicit
        // values, builtins.
        let v = list("param s = 1\nlet a = fbm(|", "param s = 1\n");
        let first = |k: Kind| v.iter().position(|c| c.kind == k).unwrap();
        assert!(first(Kind::Argument) < first(Kind::Param));
        assert!(first(Kind::Param) < first(Kind::Implicit));
        assert!(first(Kind::Implicit) < first(Kind::Builtin));
    }

    fn accept(src: &str, name: &str) -> (String, Range<usize>) {
        let (text, s) = at(src);
        let file = isoline_lang::parser::parse(&text).file;
        let all = candidates(&s, &text, &file, &compiled(&text));
        let c = all
            .iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("no {name} in {:?}", names(&all)));
        insert(c, &s).apply(&text)
    }

    /// Compiles without errors and `fmt` leaves it unchanged.
    fn clean(text: &str) {
        let c = compiled(text);
        assert!(!c.has_errors(), "{text}\n{:?}", c.diagnostics);
        assert_eq!(isoline_lang::fmt::format(text).unwrap(), text);
    }

    #[test]
    fn accepting_a_builtin_writes_its_required_arguments() {
        // No required argument: the cursor goes between the parentheses.
        let (t, sel) = accept("let a = fb|\nout o = a\n", "fbm");
        assert_eq!(t, "let a = fbm()\nout o = a\n");
        assert_eq!(sel, 12..12);
        clean(&t);
        // Required ones as the palette writes them; the first is selected.
        let (t, sel) = accept("let a = mi|\nout o = a\n", "mix");
        assert_eq!(t, "let a = mix(0.5, 0.5, 0.5)\nout o = a\n");
        assert_eq!(&t[sel], "0.5");
        clean(&t);
        let mix = builtins::lookup("mix")[0];
        let (b, _) = call_text(mix, false);
        assert_eq!(b, crate::palette::call(mix, None));
        // After a dot or a pipe the receiver is the first argument.
        let (t, _) = accept("let a = uv.le|\nout o = a\n", "length");
        assert_eq!(t, "let a = uv.length()\nout o = a\n");
        clean(&t);
        let (t, sel) = accept("let a = uv.x |> sm|\nout o = a\n", "smoothstep");
        assert_eq!(t, "let a = uv.x |> smoothstep(0.5, 0.5)\nout o = a\n");
        assert_eq!(&t[sel], "0.5");
        clean(&t);
        // With a `(` already there, only the name; the rest of the word
        // goes.
        let (t, _) = accept("let a = f|xx(uv)\nout o = a\n", "fbm");
        assert_eq!(t, "let a = fbm(uv)\nout o = a\n");
        clean(&t);
    }

    #[test]
    fn accepting_names_keywords_attributes_and_arguments() {
        let src = BLOCKS.replace("terrain.height.at(uv + warp)", "terh|");
        let (t, _) = accept(&src, "terrain.height");
        assert!(t.contains("let lit = terrain.height\n"), "{t}");
        assert!(!compiled(&t).has_errors());
        let (t, sel) = accept("param a = 1\nl|", "let");
        assert_eq!((t.as_str(), sel), ("param a = 1\nlet ", 16..16));
        let (t, sel) = accept("#[po|]\nlet a = 1\nout o = a\n", "pos");
        assert_eq!(&t[sel], "0, 0");
        clean(&t);
        let (t, sel) = accept("#[d|]\nlet a = 1\nout o = a\n", "doc");
        assert_eq!(t, "#[doc(\"\")]\nlet a = 1\nout o = a\n");
        assert_eq!(sel, 7..7);
        let (t, sel) = accept("let a = fbm(uv, oc|)\nout o = a\n", "octaves=");
        assert_eq!(t, "let a = fbm(uv, octaves=)\nout o = a\n");
        assert_eq!(sel.start, t.find(')').unwrap());
        // `terrain.` then an output.
        let src = BLOCKS.replace("terrain.height.at(uv + warp)", "terrain.co|");
        let (t, _) = accept(&src, "coast");
        assert!(t.contains("let lit = terrain.coast\n"), "{t}");
        assert!(!compiled(&t).has_errors());
    }

    #[test]
    fn accepting_is_one_undo_step() {
        use crate::history::{History, Snapshot};
        use std::time::Instant;
        let mut h = History::default();
        let t0 = Instant::now();
        // Typing `fb`, then accepting: the typing and the completion are
        // an undo step each.
        let mut text = "let a = \nout o = a\n".to_string();
        for (k, c) in "fb".chars().enumerate() {
            let before = Snapshot {
                text: text.clone(),
                cursor: 8 + k,
            };
            text.insert(8 + k, c);
            h.typed(before, &text, 9 + k, t0);
        }
        let s = site(&text, 10);
        let c = Cand::new("fbm", Kind::Builtin, "float");
        let (new, sel) = insert(&c, &s).apply(&text);
        assert_eq!(new, "let a = fbm()\nout o = a\n");
        let before = Snapshot {
            text: text.clone(),
            cursor: 10,
        };
        h.record(before, Some("completed fbm".into()));
        let current = Snapshot {
            text: new,
            cursor: sel.end,
        };
        let back = h.undo(current).unwrap();
        assert_eq!(back.state.text, "let a = fb\nout o = a\n");
        let back = h.undo(back.state).unwrap();
        assert_eq!(back.state.text, "let a = \nout o = a\n");
        assert!(!h.can_undo());
    }

    #[test]
    fn signature_hints_mark_the_current_parameter() {
        let current = |src: &str| -> Vec<String> {
            hint(&at(src).1.call.unwrap(), &File::default(), "")
                .into_iter()
                .flat_map(|l| l.into_iter().filter(|s| s.1).map(|s| s.0))
                .collect()
        };
        assert_eq!(current("let a = fbm(uv, |"), ["freq: float = 4"]);
        let first = hint(&at("let a = fbm(|").1.call.unwrap(), &File::default(), "");
        assert_eq!(first[0][0].0, "fbm(");
        assert!(first[0].last().unwrap().0.starts_with(") -> float"));
        assert!(current("let a = fbm(|")[0].starts_with("p: vec2"));
        assert!(current("let a = fbm(octaves=|")[0].starts_with("octaves:"));
        assert!(current("let a = uv |> fbm(|")[0].starts_with("freq:"));
        // Past the last parameter: none is current.
        assert!(current("let a = length(uv, |").is_empty());
    }

    #[test]
    fn the_selected_entry_has_the_help_tooltip() {
        let c = compiled(BLOCKS);
        let g = crate::graph::build(BLOCKS, &c);
        let t = |cand: &Cand| tip(cand, &g, &c.file, BLOCKS).unwrap();
        assert_eq!(
            t(&Cand::new("fbm", Kind::Builtin, "float")),
            crate::help::builtin("fbm").unwrap()
        );
        assert_eq!(
            t(&Cand::new("uv", Kind::Implicit, "vec2")),
            crate::help::implicit("uv").unwrap()
        );
        assert_eq!(
            t(&Cand::new("scale", Kind::Param, "int")),
            "param scale: int = 6 in 1..32"
        );
        let out = Cand::new("terrain.height", Kind::Output, "float").of("terrain");
        assert_eq!(t(&out), "height: float\noutput of block terrain");
        let input = Cand::new("freq", Kind::Input, "int").of("terrain");
        assert_eq!(t(&input), "freq: int\ninput of block terrain");
        let arg = Cand::new("freq=", Kind::Argument, "float").of("fbm");
        assert!(
            t(&arg).starts_with("freq: float = 4\nargument of fbm"),
            "{}",
            t(&arg)
        );
        assert!(t(&Cand::new("pos", Kind::Attribute, "")).starts_with("pos(x, y)"));
        assert!(t(&Cand::new("let", Kind::Keyword, "")).starts_with("let NAME"));
    }

    #[test]
    fn typing_opens_and_closes_the_list() {
        let fb = at("let a = fb|").1;
        let one = [Cand::new("fbm", Kind::Builtin, "float")];
        // An identifier opens it; another character or moving closes it.
        assert!(next_open(false, false, Typed::Ident, &fb, &one));
        assert!(!next_open(true, false, Typed::Other(' '), &fb, &one));
        assert!(!next_open(true, false, Typed::Moved, &fb, &one));
        assert!(next_open(true, false, Typed::Nothing, &fb, &one));
        assert!(!next_open(false, false, Typed::Nothing, &fb, &one));
        // Nothing to list, or nowhere to complete: closed.
        assert!(!next_open(true, false, Typed::Ident, &fb, &[]));
        let name = at("let fb|").1;
        assert!(!next_open(false, false, Typed::Ident, &name, &one));
        // Deleting keeps it while the word lasts (or with Ctrl+Space).
        assert!(next_open(true, false, Typed::Deleted, &fb, &one));
        let empty = at("let a = |").1;
        assert!(!next_open(true, false, Typed::Deleted, &empty, &one));
        assert!(next_open(true, true, Typed::Deleted, &empty, &one));
        // `.` opens it on a block's outputs only; `#[` on attributes.
        let out = [Cand::new("height", Kind::Output, "float")];
        let member = at("let a = terrain.|").1;
        assert!(next_open(false, false, Typed::Other('.'), &member, &out));
        assert!(!next_open(false, false, Typed::Other('.'), &member, &one));
        let attr = at("#[|").1;
        let pos = [Cand::new("pos", Kind::Attribute, "")];
        assert!(next_open(false, false, Typed::Other('['), &attr, &pos));
    }

    #[test]
    fn what_a_frame_typed() {
        use egui::Event;
        let t = |s: &str| Event::Text(s.into());
        assert_eq!(typed(&[t("fb")], true, false, true), Typed::Ident);
        assert_eq!(
            typed(&[t("f"), t("(")], true, false, true),
            Typed::Other('(')
        );
        assert_eq!(typed(&[], true, true, true), Typed::Deleted);
        assert_eq!(typed(&[], true, false, true), Typed::Other('\n'));
        let paste = [Event::Paste("fbm".into())];
        assert_eq!(typed(&paste, true, false, true), Typed::Other(' '));
        assert_eq!(typed(&[], false, false, true), Typed::Moved);
        assert_eq!(typed(&[], false, false, false), Typed::Nothing);
    }

    // ---- functions (#68) ----

    const FNS: &str = isoline_edit::fixtures::FNS;

    #[test]
    fn fns_are_listed_after_their_definition() {
        let v = list(
            "fn half(x: float) -> float = x * 0.5\nlet a = ha|",
            "out o = 1",
        );
        let c = find(&v, "half").unwrap();
        assert_eq!((c.kind, c.ty.as_str()), (Kind::Fn, "float"));
        assert_eq!(c.kind.label(), "fn");
        // Not before it, nor as a top-level name.
        let v = list(
            "let a = ha|\nfn half(x: float) -> float = x * 0.5",
            "out o = 1",
        );
        assert!(find(&v, "half").is_none());
        // In a block body, and as a method.
        let v = list(
            "fn half(x: float) -> float = x * 0.5\nblock b(v = 1.0) -> o {\n    v + ha|\n}",
            "out o = 1",
        );
        assert_eq!(find(&v, "half").unwrap().kind, Kind::Fn);
        let v = list(
            "fn half(x: float) -> float = x * 0.5\nlet a = uv.x.ha|",
            "out o = 1",
        );
        assert_eq!(find(&v, "half").unwrap().kind, Kind::Fn);
        // `fn` is a statement keyword.
        assert!(find(&list("f|", "out o = 1"), "fn").is_some());
    }

    #[test]
    fn inside_a_fn_its_parameters_and_lets() {
        let (_, s) = at("fn f(a: float) -> float = a + |");
        assert!(s.func.is_some() && s.body.is_none());
        let v = list(
            "param top = 1\nfn f(alpha: float, beta: vec2) -> float = al|",
            "out o = 1",
        );
        let c = find(&v, "alpha").unwrap();
        assert_eq!((c.kind, c.ty.as_str()), (Kind::Parameter, "float"));
        assert_eq!(c.of.as_deref(), Some("f"));
        let v = list("fn f(alpha: float, beta: vec2) -> float = be|", "out o = 1");
        assert_eq!(find(&v, "beta").unwrap().ty, "vec2");
        // The closed scope: no top-level names.
        assert!(
            find(
                &list("param top = 1\nfn f(a: float) -> float = to|", "out o = 1"),
                "top"
            )
            .is_none()
        );
        // A block body: parameters and the lets so far.
        let v = list(
            "fn f(alpha: float) -> float {\n    let aa = alpha\n    a|\n}",
            "out o = 1",
        );
        assert!(find(&v, "alpha").is_some() && find(&v, "aa").is_some());
        // Header names and types are not completed.
        assert_eq!(ctx("fn f(al|"), Ctx::None);
        assert_eq!(ctx("fn f(a: fl|"), Ctx::None);
        assert_eq!(ctx("fn f(a: float) -> fl|"), Ctx::None);
        assert_eq!(ctx("fn na|"), Ctx::None);
        // After the fn, the scope is the top level again.
        let v = list(
            "param top = 1\nfn f(a: float) -> float = a\nlet b = to|",
            "param top = 1",
        );
        assert!(find(&v, "top").is_some() && find(&v, "a").is_none());
    }

    #[test]
    fn fn_calls_get_arguments_hints_and_call_text() {
        // Argument names where an argument starts.
        let v = list(&format!("{FNS}let z = ring(uv, |"), FNS);
        let names = names(&v);
        assert!(names.contains(&"r=") && names.contains(&"w="), "{names:?}");
        assert!(!names.contains(&"p="));
        // The signature hint, current parameter marked.
        let (text, s) = at(&format!("{FNS}let z = ring(uv, |"));
        let file = isoline_lang::parser::parse(&text).file;
        let h = hint(s.call.as_ref().unwrap(), &file, &text);
        assert_eq!(h.len(), 1);
        let current: Vec<&str> = h[0]
            .iter()
            .filter(|(_, c)| *c)
            .map(|(t, _)| t.as_str())
            .collect();
        assert_eq!(current, ["r: float"]);
        // Accepting writes the call with its required arguments.
        let c = find(&list(&format!("{FNS}let z = rin|"), FNS), "ring")
            .unwrap()
            .clone();
        let (text, s) = at(&format!("{FNS}let z = rin|"));
        let ins = insert(&c, &s);
        assert_eq!(ins.text, "ring(uv, 0.5)");
        assert_eq!(&ins.text[ins.select.clone()], "uv");
        let _ = text;
        // After a pipe the receiver is the first argument.
        let (_, s) = at(&format!("{FNS}let z = uv |> rin|"));
        assert_eq!(insert(&c, &s).text, "ring(0.5)");
        // The tooltips.
        let src = FNS;
        let cc = compiled(src);
        let g = crate::graph::build(src, &cc);
        assert!(tip(&c, &g, &cc.file, src).unwrap().starts_with("fn ring("));
        let arg = Cand::new("w=", Kind::Argument, "float").of("ring");
        assert_eq!(
            tip(&arg, &g, &cc.file, src).unwrap(),
            "w: float = 0.02\nargument of fn ring"
        );
        let p = Cand::new("p", Kind::Parameter, "vec2").of("ring");
        assert_eq!(
            tip(&p, &g, &cc.file, src).unwrap(),
            "p: vec2\nparameter of fn ring"
        );
    }
}
