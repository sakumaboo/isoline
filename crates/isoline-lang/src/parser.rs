//! Recursive-descent parser. Recovers per statement, at a statement keyword
//! (or `#[`, which starts a statement's attributes) that begins a line, so
//! that one typo produces one error; each broken span becomes an
//! [`ErrorItem`] (#49).
//! Inside a block body it recovers at `let` or at the `}` that closes the body
//! (docs/reference/language.md).

use crate::ast::*;
use crate::diag::{Diagnostic, Span};
use crate::lexer::{Tok, Token, lex, parse_color, srgb_to_linear};

pub struct Parsed {
    pub file: File,
    pub diagnostics: Vec<Diagnostic>,
}

pub fn parse(src: &str) -> Parsed {
    let lexed = lex(src);
    let mut p = Parser {
        src,
        toks: lexed.tokens,
        pos: 0,
        diags: lexed.diagnostics,
        head: None,
        unrecovered: false,
        in_fn: false,
    };
    let mut stmts = Vec::new();
    let mut errors = Vec::new();
    while p.peek() != Tok::Eof {
        let start = p.pos;
        p.head = None;
        let diagnostic;
        if p.peek().starts_item() {
            match p.item() {
                Ok(s) => {
                    stmts.push(s);
                    continue;
                }
                Err(d) => {
                    diagnostic = p.diags.len();
                    p.diags.push(d);
                    p.recover();
                }
            }
        } else {
            diagnostic = p.diags.len();
            let t = p.toks[p.pos];
            p.diags.push(
                Diagnostic::error(
                    "E0101",
                    format!("expected a statement, found {}", t.tok.describe()),
                )
                .at(
                    t.span,
                    "statements start with `param`, `let`, `pass`, `out`, `set`, `block` or `fn`",
                ),
            );
            p.pos += 1;
            p.recover();
        }
        errors.push(p.error_item(start, diagnostic, stmts.len()));
    }
    Parsed {
        file: File {
            stmts,
            comments: lexed.comments,
            errors,
            unrecovered: p.unrecovered,
        },
        diagnostics: p.diags,
    }
}

type PResult<T> = Result<T, Diagnostic>;

/// A parsed block header, before the body.
struct Header {
    name: Ident,
    inputs: Vec<BlockInput>,
    inputs_span: Span,
    arrow: Span,
    outputs: Vec<BlockOutput>,
    outputs_span: Span,
    outputs_parens: bool,
    header: Span,
}

struct Parser<'a> {
    src: &'a str,
    toks: Vec<Token>,
    pos: usize,
    diags: Vec<Diagnostic>,
    /// What [`Parser::item`] read before the statement itself, for the
    /// [`ErrorItem`] made if the statement then fails.
    head: Option<Head>,
    /// See [`File::unrecovered`].
    unrecovered: bool,
    /// The body being parsed is a `fn`'s, not a block's (for messages).
    in_fn: bool,
}

/// The attributes, keyword and name at the start of an item.
#[derive(Default)]
struct Head {
    attrs: Vec<Attr>,
    attr_groups: Vec<Span>,
    kind: Option<StmtKind>,
    name: Option<Ident>,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Tok {
        self.toks[self.pos].tok
    }

    fn peek_at(&self, k: usize) -> Tok {
        self.toks[(self.pos + k).min(self.toks.len() - 1)].tok
    }

    fn bump(&mut self) -> Token {
        let t = self.toks[self.pos];
        if t.tok != Tok::Eof {
            self.pos += 1;
        }
        t
    }

    fn text(&self, t: Token) -> &'a str {
        &self.src[t.span.range()]
    }

    fn eat(&mut self, tok: Tok) -> Option<Token> {
        if self.peek() == tok {
            Some(self.bump())
        } else {
            None
        }
    }

    fn unexpected(&self, what: &str) -> Diagnostic {
        let t = self.toks[self.pos];
        let found = if t.tok == Tok::Ident {
            format!("`{}`", self.text(t))
        } else {
            t.tok.describe().to_string()
        };
        Diagnostic::error("E0101", format!("expected {what}, found {found}"))
            .at(t.span, format!("expected {what}"))
    }

    /// Is the next token a `(` that may continue an expression as a call's
    /// argument list? `( IDENT :` never does: it starts a block's named tail
    /// (docs/reference/language.md).
    fn call_parens_ahead(&self) -> bool {
        self.peek() == Tok::LParen && !self.named_tail_ahead()
    }

    /// `( IDENT :`
    fn named_tail_ahead(&self) -> bool {
        self.peek() == Tok::LParen && self.peek_at(1) == Tok::Ident && self.peek_at(2) == Tok::Colon
    }

    /// The span of the last token consumed.
    fn prev_span(&self) -> Span {
        self.toks[self.pos.saturating_sub(1)].span
    }

    fn expect(&mut self, tok: Tok) -> PResult<Token> {
        self.eat(tok).ok_or_else(|| self.unexpected(tok.describe()))
    }

    fn ident(&mut self, what: &str) -> PResult<Ident> {
        if self.peek() == Tok::Ident {
            let t = self.bump();
            Ok(Ident {
                name: self.text(t).to_string(),
                span: t.span,
            })
        } else {
            Err(self.unexpected(what))
        }
    }

    /// Skip to the next statement start: a statement keyword or `#[` that is
    /// the first token on its line, outside any `{ }` opened while skipping
    /// (a `block` keyword, or the `#[` groups of one, always counts: bodies
    /// cannot nest). If a `{` is never closed the braces are ignored, and the
    /// file is marked unrecovered when that finds a statement they hid.
    fn recover(&mut self) {
        let from = self.pos;
        let mut depth = 0usize;
        while self.peek() != Tok::Eof {
            match self.peek() {
                Tok::LBrace => depth += 1,
                Tok::RBrace => depth = depth.saturating_sub(1),
                t if t.starts_item()
                    && self.line_start(self.pos)
                    && (depth == 0 || self.block_ahead()) =>
                {
                    return;
                }
                _ => {}
            }
            self.pos += 1;
        }
        if depth == 0 {
            return;
        }
        self.pos = from;
        while self.peek() != Tok::Eof && !(self.peek().starts_item() && self.line_start(self.pos)) {
            self.pos += 1;
        }
        if self.peek() != Tok::Eof {
            self.unrecovered = true;
        }
    }

    /// Is token `i` the first on its line?
    fn line_start(&self, i: usize) -> bool {
        i == 0
            || self.src[self.toks[i - 1].span.end as usize..self.toks[i].span.start as usize]
                .contains('\n')
    }

    /// Does a `block` or `fn` keyword start here, possibly after `#[...]` groups?
    fn block_ahead(&self) -> bool {
        let mut i = self.pos;
        while self.toks[i].tok == Tok::HashBracket {
            while !matches!(self.toks[i].tok, Tok::RBracket | Tok::Eof) {
                i += 1;
            }
            if self.toks[i].tok == Tok::Eof {
                return false;
            }
            i += 1;
        }
        matches!(self.toks[i].tok, Tok::Block | Tok::Fn)
    }

    /// The [`ErrorItem`] for tokens `start..self.pos`, which follow the first
    /// `at` statements; its error is diagnostic `diagnostic`.
    fn error_item(&mut self, start: usize, diagnostic: usize, at: usize) -> ErrorItem {
        let last = self.pos.max(start + 1) - 1;
        let head = self.head.take().unwrap_or_default();
        ErrorItem {
            span: self.toks[start].span.to(self.toks[last].span),
            diagnostic,
            kind: head.kind,
            name: head.name,
            attrs: head.attrs,
            attr_groups: head.attr_groups,
            at,
        }
    }

    /// A block body was never closed: if it took in a `let` that starts a
    /// line with no indent (a top-level one, most likely), say that recovery
    /// may have misread the file.
    fn unclosed_body(&mut self, lets: &[Stmt]) {
        if lets.iter().any(|s| self.col0(s.span)) {
            self.unrecovered = true;
        }
    }

    /// Does `span` start a line, with no indent?
    fn col0(&self, span: Span) -> bool {
        let at = span.start as usize;
        at == 0 || self.src[..at].ends_with('\n')
    }

    /// `attrs stmt`: zero or more `#[...]` groups, then the statement they belong to.
    fn item(&mut self) -> PResult<Stmt> {
        let mut attrs = Vec::new();
        let mut attr_groups = Vec::new();
        while let Some(open) = self.eat(Tok::HashBracket) {
            loop {
                attrs.push(self.attr()?);
                if self.eat(Tok::Comma).is_none() || self.peek() == Tok::RBracket {
                    break;
                }
            }
            if self.peek() != Tok::RBracket {
                return Err(self.unexpected("`,` or `]`"));
            }
            let close = self.bump();
            attr_groups.push(open.span.to(close.span));
        }
        let kind = match self.peek() {
            Tok::Param => Some(StmtKind::Param),
            Tok::Let => Some(StmtKind::Let),
            Tok::Out => Some(StmtKind::Out),
            Tok::Set => Some(StmtKind::Set),
            Tok::Block => Some(StmtKind::Block),
            Tok::Fn => Some(StmtKind::Fn),
            Tok::Pass => Some(StmtKind::Pass),
            _ => None,
        };
        let next = self.toks[(self.pos + 1).min(self.toks.len() - 1)];
        self.head = Some(Head {
            attrs: attrs.clone(),
            attr_groups: attr_groups.clone(),
            kind,
            name: (kind.is_some() && next.tok == Tok::Ident).then(|| Ident {
                name: self.text(next).to_string(),
                span: next.span,
            }),
        });
        if kind.is_none() {
            let groups = attr_groups[0].to(*attr_groups.last().unwrap());
            let mut d = attr_not_allowed(groups);
            let t = self.toks[self.pos];
            if t.tok != Tok::Eof {
                d = d.with(
                    t.span,
                    format!("expected a statement, found {}", t.tok.describe()),
                );
            }
            return Err(d);
        }
        let mut stmt = match self.peek() {
            Tok::Block => self.block_item()?,
            Tok::Fn => self.fn_item()?,
            _ => self.stmt()?,
        };
        stmt.attrs = attrs;
        stmt.attr_groups = attr_groups;
        Ok(stmt)
    }

    /// `name` or `name(arg, ...)`; each arg is an expression or a string.
    fn attr(&mut self) -> PResult<Attr> {
        let name = self.ident("an attribute name")?;
        let mut args = Vec::new();
        let mut span = name.span;
        if self.eat(Tok::LParen).is_some() {
            while self.peek() != Tok::RParen {
                let arg = match self.eat(Tok::Str) {
                    Some(t) => AttrArg::Str(unescape(self.text(t)), t.span),
                    None => AttrArg::Expr(self.expr()?),
                };
                args.push(arg);
                if self.eat(Tok::Comma).is_none() {
                    break;
                }
            }
            if self.peek() != Tok::RParen {
                return Err(self.unexpected("`,` or `)`"));
            }
            span = span.to(self.bump().span);
        }
        Ok(Attr { name, args, span })
    }

    fn stmt(&mut self) -> PResult<Stmt> {
        let kw = self.bump();
        let kind = match kw.tok {
            Tok::Param => StmtKind::Param,
            Tok::Let => StmtKind::Let,
            Tok::Out => StmtKind::Out,
            Tok::Pass => StmtKind::Pass,
            _ => StmtKind::Set,
        };
        let name = self.ident("a name")?;
        let ty = if kind != StmtKind::Set && self.eat(Tok::Colon).is_some() {
            Some(self.ident("a type")?)
        } else {
            None
        };
        self.expect(Tok::Eq)?;
        let value = self.expr()?;
        let range = if kind == StmtKind::Param && self.eat(Tok::In).is_some() {
            let lo = self.additive()?;
            self.expect(Tok::DotDot)?;
            let hi = self.additive()?;
            Some((lo, hi))
        } else {
            None
        };
        let pass = if kind == StmtKind::Pass {
            Some(Box::new(self.pass_settings()?))
        } else {
            None
        };
        let end = self.toks[self.pos.saturating_sub(1)].span;
        if !self.peek().starts_item() && self.peek() != Tok::Eof {
            let mut d = self.unexpected("the end of the statement");
            if self.peek() == Tok::In && kind != StmtKind::Param {
                d = d.note("ranges (`in LO..HI`) are only allowed on `param`");
            }
            if self.peek() == Tok::With && kind != StmtKind::Pass {
                d = d.note("settings (`with res=…`) are only allowed on `pass`");
            }
            return Err(d);
        }
        Ok(Stmt {
            kind,
            name,
            ty,
            value,
            range,
            span: kw.span.to(end),
            attrs: Vec::new(),
            attr_groups: Vec::new(),
            block: None,
            func: None,
            pass,
        })
    }

    /// `[with name=value ("," name=value)*]` after a `pass` item's value
    /// (docs/design/passes.md). `with` ends the value as `in` ends a param's.
    fn pass_settings(&mut self) -> PResult<PassSettings> {
        let Some(with) = self.eat(Tok::With) else {
            return Ok(PassSettings::default());
        };
        let mut settings = Vec::new();
        loop {
            let name = self.ident("a setting name (`res` or `addr`)")?;
            if self.peek() != Tok::Eq {
                return Err(self
                    .unexpected("`=`")
                    .note("settings are written `res=512` or `addr=clamp`"));
            }
            self.bump();
            let value = self.expr()?;
            let span = name.span.to(value.span);
            settings.push(PassSetting { name, value, span });
            if self.eat(Tok::Comma).is_none() {
                break;
            }
        }
        Ok(PassSettings {
            with: Some(with.span),
            settings,
        })
    }

    /// `block NAME(inputs) -> outputs { body }`. A malformed header skips the
    /// body that follows it (if any) so its `let`s are not read as top-level
    /// statements; errors inside the body are recovered there.
    fn block_item(&mut self) -> PResult<Stmt> {
        let kw = self.bump();
        let mut h = match self.block_header() {
            Ok(h) => h,
            Err(d) => {
                self.skip_block();
                return Err(d);
            }
        };
        h.header = kw.span.to(self.prev_span());
        let open = match self.expect(Tok::LBrace) {
            Ok(t) => t,
            Err(d) => {
                self.skip_block();
                return Err(d);
            }
        };
        let (lets, tail, close) = self.body(&h.name, open.span);
        let end = h.name.span.end as usize;
        Ok(Stmt {
            kind: StmtKind::Block,
            name: h.name,
            ty: None,
            value: Expr {
                kind: ExprKind::Error,
                span: Span::new(end, end),
            },
            range: None,
            span: kw.span.to(close),
            attrs: Vec::new(),
            attr_groups: Vec::new(),
            block: Some(Box::new(Block {
                inputs: h.inputs,
                inputs_span: h.inputs_span,
                arrow: h.arrow,
                outputs: h.outputs,
                outputs_span: h.outputs_span,
                outputs_parens: h.outputs_parens,
                header: h.header,
                body: open.span.to(close),
                lets,
                tail,
            })),
            func: None,
            pass: None,
        })
    }

    /// `NAME(inputs) -> outputs`, after `block`.
    fn block_header(&mut self) -> PResult<Header> {
        let name = self.ident("a block name")?;
        let open = self.expect(Tok::LParen)?;
        let mut inputs = Vec::new();
        while self.peek() != Tok::RParen {
            let iname = self.ident("an input name")?;
            let ty = if self.eat(Tok::Colon).is_some() {
                Some(self.ident("a type")?)
            } else {
                None
            };
            let binding = if self.eat(Tok::Eq).is_some() {
                Some(self.expr()?)
            } else {
                None
            };
            let span = iname.span.to(self.prev_span());
            inputs.push(BlockInput {
                name: iname,
                ty,
                binding,
                span,
            });
            if self.eat(Tok::Comma).is_none() {
                break;
            }
        }
        if self.peek() != Tok::RParen {
            return Err(self.unexpected("`,` or `)`"));
        }
        let inputs_span = open.span.to(self.bump().span);
        let Some(arrow) = self.eat(Tok::Arrow) else {
            return Err(self.unexpected("`->`").note(
                "a block declares its outputs after `->`: `block NAME(...) -> out: float { ... }`",
            ));
        };
        let start = self.toks[self.pos].span;
        let parens = self.eat(Tok::LParen).is_some();
        let mut outputs = Vec::new();
        loop {
            let oname = self.ident("an output name")?;
            let ty = if self.eat(Tok::Colon).is_some() {
                Some(self.ident("a type")?)
            } else {
                None
            };
            let span = oname.span.to(self.prev_span());
            outputs.push(BlockOutput {
                name: oname,
                ty,
                span,
            });
            if !parens || self.eat(Tok::Comma).is_none() || self.peek() == Tok::RParen {
                break;
            }
        }
        if parens && self.eat(Tok::RParen).is_none() {
            return Err(self.unexpected("`,` or `)`"));
        }
        Ok(Header {
            name,
            inputs,
            inputs_span,
            arrow: arrow.span,
            outputs,
            outputs_span: start.to(self.prev_span()),
            outputs_parens: parens,
            header: Span::default(),
        })
    }

    /// `("block", "output")` or `("fn", "result")`, for body messages.
    fn body_words(&self) -> (&'static str, &'static str) {
        if self.in_fn {
            ("fn", "result")
        } else {
            ("block", "output")
        }
    }

    /// `fn NAME(params) -> TYPE = expr` or `fn NAME(params) -> TYPE { body }`
    /// (docs/reference/language.md). A malformed header skips the body that follows
    /// it, as for a block.
    fn fn_item(&mut self) -> PResult<Stmt> {
        let kw = self.bump();
        let (name, params, params_span, arrow, ret) = match self.fn_header() {
            Ok(h) => h,
            Err(d) => {
                self.skip_block();
                return Err(d);
            }
        };
        let header = kw.span.to(ret.span);
        let (body, lets, tail, end) = if self.eat(Tok::Eq).is_some() {
            let e = self.expr()?;
            if !self.peek().starts_item() && self.peek() != Tok::Eof {
                return Err(self.unexpected("the end of the statement"));
            }
            let span = e.span;
            (
                None,
                Vec::new(),
                Tail {
                    kind: TailKind::Expr(e),
                    span,
                },
                span,
            )
        } else if let Some(open) = self.eat(Tok::LBrace) {
            self.in_fn = true;
            let (lets, tail, close) = self.body(&name, open.span);
            self.in_fn = false;
            (Some(open.span.to(close)), lets, tail, close)
        } else {
            let d = self
                .unexpected("`=` or `{`")
                .note("a fn's body is `= EXPR` or `{ … }`");
            self.skip_block();
            return Err(d);
        };
        let at = name.span.end as usize;
        Ok(Stmt {
            kind: StmtKind::Fn,
            name,
            ty: None,
            value: Expr {
                kind: ExprKind::Error,
                span: Span::new(at, at),
            },
            range: None,
            span: kw.span.to(end),
            attrs: Vec::new(),
            attr_groups: Vec::new(),
            block: None,
            func: Some(Box::new(FnDef {
                params,
                params_span,
                arrow,
                ret,
                header,
                body,
                lets,
                tail,
            })),
            pass: None,
        })
    }

    /// `NAME(params) -> TYPE`, after `fn`.
    #[allow(clippy::type_complexity)]
    fn fn_header(&mut self) -> PResult<(Ident, Vec<FnParam>, Span, Span, Ident)> {
        let name = self.ident("a function name")?;
        let open = self.expect(Tok::LParen)?;
        let mut params = Vec::new();
        while self.peek() != Tok::RParen {
            let pname = self.ident("a parameter name")?;
            let ty = if self.eat(Tok::Colon).is_some() {
                Some(self.ident("a type")?)
            } else {
                None
            };
            let default = if self.eat(Tok::Eq).is_some() {
                Some(self.expr()?)
            } else {
                None
            };
            let span = pname.span.to(self.prev_span());
            params.push(FnParam {
                name: pname,
                ty,
                default,
                span,
            });
            if self.eat(Tok::Comma).is_none() {
                break;
            }
        }
        if self.peek() != Tok::RParen {
            return Err(self.unexpected("`,` or `)`"));
        }
        let params_span = open.span.to(self.bump().span);
        let Some(arrow) = self.eat(Tok::Arrow) else {
            return Err(self
                .unexpected("`->`")
                .note("a fn declares its result type: `fn NAME(p: vec2) -> float = …`"));
        };
        let ret = self.ident("a type").map_err(|d| {
            d.note("a fn declares its result type: `fn NAME(p: vec2) -> float = …`")
        })?;
        Ok((name, params, params_span, arrow.span, ret))
    }

    /// After a malformed header: skip the block's body if one follows before the
    /// next statement, so its `let`s are not read as top-level statements.
    fn skip_block(&mut self) {
        while !matches!(
            self.peek(),
            Tok::Eof
                | Tok::Param
                | Tok::Let
                | Tok::Out
                | Tok::Set
                | Tok::Block
                | Tok::Fn
                | Tok::Pass
                | Tok::HashBracket
        ) {
            if self.bump().tok == Tok::LBrace {
                while !matches!(
                    self.peek(),
                    Tok::Eof | Tok::RBrace | Tok::Block | Tok::Fn | Tok::LBrace
                ) {
                    self.pos += 1;
                }
                self.eat(Tok::RBrace);
                return;
            }
        }
    }

    /// `{` has been read: `let*`, the tail, `}`. Returns the lets, the tail and
    /// the span of the closing `}` (or of the block's last token if the `}` is
    /// missing). Never fails: errors are recorded and recovered here.
    fn body(&mut self, name: &Ident, open: Span) -> (Vec<Stmt>, Tail, Span) {
        let mut lets: Vec<Stmt> = Vec::new();
        let error_tail = |span: Span| Tail {
            kind: TailKind::Error,
            span,
        };
        loop {
            let at = self.pos;
            let t = self.toks[at];
            match t.tok {
                Tok::Let => match self.body_let() {
                    Ok(s) => lets.push(s),
                    Err(d) => {
                        self.diags.push(d);
                        if !self.body_recover(at, true) {
                            self.unclosed_body(&lets);
                            let end = self.prev_span();
                            return (lets, error_tail(end), end);
                        }
                    }
                },
                Tok::HashBracket => {
                    // Skip the group and carry on with the body.
                    self.bump();
                    while !matches!(
                        self.peek(),
                        Tok::RBracket | Tok::Let | Tok::RBrace | Tok::Eof
                    ) {
                        self.pos += 1;
                    }
                    self.eat(Tok::RBracket);
                    self.diags
                        .push(attr_not_allowed(t.span.to(self.prev_span())));
                }
                Tok::Param | Tok::Out | Tok::Set | Tok::Block | Tok::Fn | Tok::Pass => {
                    let (item, result) = self.body_words();
                    self.diags.push(
                        self.unexpected(&format!("`let` or the {item}'s {result} expression"))
                            .note(format!(
                                "a {item} body contains only `let`s and its {result} expression"
                            )),
                    );
                    self.bump();
                    if matches!(t.tok, Tok::Block | Tok::Fn) {
                        // Skip a nested block whole, unless the outer body is
                        // unclosed and this is really the next top-level block.
                        self.skip_block();
                        if self.body_closed_ahead() {
                            continue;
                        }
                        self.pos = at;
                        self.unclosed_body(&lets);
                        let end = self.prev_span();
                        return (lets, error_tail(end), end);
                    }
                    if !self.body_recover(at, true) {
                        self.unclosed_body(&lets);
                        let end = self.prev_span();
                        return (lets, error_tail(end), end);
                    }
                }
                Tok::RBrace => {
                    let (item, result) = self.body_words();
                    let mut d = Diagnostic::error(
                        "E0103",
                        format!("{item} `{}` has no {result} expression", name.name),
                    )
                    .at(t.span, "expected an expression before `}`");
                    if let Some(l) = lets.last()
                        && self.continued_line(&l.value)
                    {
                        d = d.note(format!(
                            "the last line was read as part of `let {} = …`; bind the {result} to a `let` and end the body with its name",
                            l.name.name
                        ));
                    }
                    self.diags.push(d);
                    self.bump();
                    return (lets, error_tail(t.span), t.span);
                }
                Tok::Eof => {
                    let (item, result) = self.body_words();
                    self.diags.push(
                        self.unexpected(&format!("the {item}'s {result} expression"))
                            .with(open, "this body is never closed"),
                    );
                    self.unclosed_body(&lets);
                    let end = self.prev_span();
                    return (lets, error_tail(t.span), end);
                }
                _ => {
                    return match self.tail() {
                        Ok(tail) => self.close_body(lets, tail, open),
                        Err(d) => {
                            self.diags.push(d);
                            if !self.body_recover(at, true) {
                                self.unclosed_body(&lets);
                                let end = self.prev_span();
                                return (lets, error_tail(end), end);
                            }
                            if self.peek() == Tok::Let {
                                continue;
                            }
                            let close = self.bump().span;
                            (lets, error_tail(close), close)
                        }
                    };
                }
            }
        }
    }

    /// The tail has been read: expect the `}`.
    fn close_body(&mut self, lets: Vec<Stmt>, tail: Tail, open: Span) -> (Vec<Stmt>, Tail, Span) {
        if let Some(close) = self.eat(Tok::RBrace) {
            return (lets, tail, close.span);
        }
        let (item, result) = self.body_words();
        let d = self
            .unexpected("`}`")
            .with(open, "the body starts here")
            .note(format!(
                "the {result} expression is the last thing in a {item} body"
            ));
        self.diags.push(d);
        // A top-level item right after the tail: only the `}` is missing.
        if matches!(
            self.peek(),
            Tok::Eof
                | Tok::Param
                | Tok::Out
                | Tok::Set
                | Tok::Block
                | Tok::Fn
                | Tok::Pass
                | Tok::HashBracket
        ) {
            self.unclosed_body(&lets);
            let end = self.prev_span();
            return (lets, tail, end);
        }
        let at = self.pos;
        if self.body_recover(at, false) {
            let close = self.bump().span;
            return (lets, tail, close);
        }
        self.unclosed_body(&lets);
        let end = self.prev_span();
        (lets, tail, end)
    }

    /// After an error inside a body: skip to the next `let` (if `at_let`) or to
    /// the `}` that closes the body, and return `true`. If the body turns out to
    /// have no `}` (the scan reaches `block`, a `{` or the end of the file
    /// first), rewind to token `from`, where the failed piece started, resume at
    /// the next top-level item after it and return `false`, so nothing after the
    /// block is lost.
    fn body_recover(&mut self, from: usize, at_let: bool) -> bool {
        if self.body_closed_ahead() {
            while !(self.peek() == Tok::RBrace || at_let && self.peek() == Tok::Let) {
                self.pos += 1;
            }
            return true;
        }
        self.pos = from;
        // A misplaced `param`/`out`/`set`/`block` is the top-level statement
        // that follows the unclosed body: parse it there.
        if !matches!(
            self.peek(),
            Tok::Param | Tok::Out | Tok::Set | Tok::Block | Tok::Fn | Tok::Pass
        ) {
            // Skipping a piece with no indent: most likely a top-level `let`
            // that the unclosed body took in, now lost.
            if self.col0(self.toks[self.pos].span) {
                self.unrecovered = true;
            }
            self.pos += 1;
            self.recover();
        }
        false
    }

    /// Is there a `}` ahead before the next `block`, `{` or the end of the
    /// file? Bodies cannot nest, so if not, the current body is never closed.
    fn body_closed_ahead(&self) -> bool {
        self.toks[self.pos..]
            .iter()
            .map(|t| t.tok)
            .take_while(|t| !matches!(t, Tok::Block | Tok::Fn | Tok::LBrace | Tok::Eof))
            .any(|t| t == Tok::RBrace)
    }

    /// A body `let`: like a top-level one, but it ends at any token that cannot
    /// continue its value (the next `let`, the tail or `}`).
    fn body_let(&mut self) -> PResult<Stmt> {
        let kw = self.bump();
        let name = self.ident("a name")?;
        let ty = if self.eat(Tok::Colon).is_some() {
            Some(self.ident("a type")?)
        } else {
            None
        };
        self.expect(Tok::Eq)?;
        let value = self.expr()?;
        Ok(Stmt {
            kind: StmtKind::Let,
            name,
            ty,
            value,
            range: None,
            span: kw.span.to(self.prev_span()),
            attrs: Vec::new(),
            attr_groups: Vec::new(),
            block: None,
            func: None,
            pass: None,
        })
    }

    /// The named tail `( IDENT : expr, ... )`, or an expression.
    fn tail(&mut self) -> PResult<Tail> {
        if !self.named_tail_ahead() {
            let e = self.expr()?;
            let span = e.span;
            return Ok(Tail {
                kind: TailKind::Expr(e),
                span,
            });
        }
        let open = self.bump();
        let mut entries = Vec::new();
        loop {
            let name = self.ident("an output name")?;
            self.expect(Tok::Colon)?;
            let value = self.expr()?;
            let span = name.span.to(value.span);
            entries.push(TailEntry { name, value, span });
            if self.eat(Tok::Comma).is_none() || self.peek() == Tok::RParen {
                break;
            }
        }
        if self.peek() != Tok::RParen {
            return Err(self.unexpected("`,` or `)`"));
        }
        let close = self.bump();
        Ok(Tail {
            kind: TailKind::Named(entries),
            span: open.span.to(close.span),
        })
    }

    /// Does a line inside `value` (other than its first) start with `-` or `(`?
    /// Then that line was probably meant as the block's tail (E0103's note).
    fn continued_line(&self, value: &Expr) -> bool {
        let inside: Vec<&Token> = self
            .toks
            .iter()
            .filter(|t| value.span.start <= t.span.start && t.span.end <= value.span.end)
            .collect();
        inside.windows(2).any(|w| {
            matches!(w[1].tok, Tok::Minus | Tok::LParen)
                && self.src[w[0].span.end as usize..w[1].span.start as usize].contains('\n')
        })
    }

    fn expr(&mut self) -> PResult<Expr> {
        let mut lhs = self.additive()?;
        while self.eat(Tok::Pipe).is_some() {
            let func = self.ident("a function name after `|>`")?;
            let (mut args, parens, end) = if self.call_parens_ahead() {
                let (a, end) = self.args()?;
                (a, true, end)
            } else {
                (Vec::new(), false, func.span)
            };
            let span = lhs.span.to(end);
            args.insert(
                0,
                Arg {
                    name: None,
                    value: lhs,
                },
            );
            lhs = Expr {
                kind: ExprKind::Call {
                    func,
                    args,
                    style: CallStyle::Pipe { parens },
                },
                span,
            };
        }
        Ok(lhs)
    }

    fn additive(&mut self) -> PResult<Expr> {
        let mut lhs = self.term()?;
        loop {
            let op = match self.peek() {
                Tok::Plus => BinaryOp::Add,
                Tok::Minus => BinaryOp::Sub,
                _ => return Ok(lhs),
            };
            self.bump();
            let rhs = self.term()?;
            lhs = binary(op, lhs, rhs);
        }
    }

    fn term(&mut self) -> PResult<Expr> {
        let mut lhs = self.unary()?;
        loop {
            let op = match self.peek() {
                Tok::Star => BinaryOp::Mul,
                Tok::Slash => BinaryOp::Div,
                Tok::Percent => BinaryOp::Rem,
                _ => return Ok(lhs),
            };
            self.bump();
            let rhs = self.unary()?;
            lhs = binary(op, lhs, rhs);
        }
    }

    fn unary(&mut self) -> PResult<Expr> {
        if let Some(t) = self.eat(Tok::Minus) {
            let e = self.unary()?;
            let span = t.span.to(e.span);
            return Ok(Expr {
                kind: ExprKind::Neg(Box::new(e)),
                span,
            });
        }
        self.postfix()
    }

    fn postfix(&mut self) -> PResult<Expr> {
        let mut e = self.primary()?;
        while self.eat(Tok::Dot).is_some() {
            let name = self.ident("a method or swizzle after `.`")?;
            if self.call_parens_ahead() {
                let (mut args, end) = self.args()?;
                let span = e.span.to(end);
                args.insert(
                    0,
                    Arg {
                        name: None,
                        value: e,
                    },
                );
                e = Expr {
                    kind: ExprKind::Call {
                        func: name,
                        args,
                        style: CallStyle::Method { parens: true },
                    },
                    span,
                };
            } else if is_swizzle(&name.name) {
                let span = e.span.to(name.span);
                e = Expr {
                    kind: ExprKind::Swizzle {
                        base: Box::new(e),
                        comps: name,
                    },
                    span,
                };
            } else {
                let span = e.span.to(name.span);
                e = Expr {
                    kind: ExprKind::Call {
                        func: name,
                        args: vec![Arg {
                            name: None,
                            value: e,
                        }],
                        style: CallStyle::Method { parens: false },
                    },
                    span,
                };
            }
        }
        Ok(e)
    }

    fn primary(&mut self) -> PResult<Expr> {
        let t = self.toks[self.pos];
        match t.tok {
            Tok::Int | Tok::Float => {
                self.bump();
                let text = self.text(t);
                let value: f64 = text.parse().map_err(|_| {
                    Diagnostic::error("E0002", format!("invalid number `{text}`")).at(t.span, "")
                })?;
                Ok(Expr {
                    kind: ExprKind::Number {
                        value,
                        is_int: t.tok == Tok::Int,
                    },
                    span: t.span,
                })
            }
            Tok::Color => {
                self.bump();
                let c = parse_color(self.text(t)).unwrap_or([0.0, 0.0, 0.0, 1.0]);
                Ok(Expr {
                    kind: ExprKind::Color([
                        srgb_to_linear(c[0]),
                        srgb_to_linear(c[1]),
                        srgb_to_linear(c[2]),
                        c[3],
                    ]),
                    span: t.span,
                })
            }
            Tok::Ident => {
                let name = self.ident("a name")?;
                if self.call_parens_ahead() {
                    let (args, end) = self.args()?;
                    let span = name.span.to(end);
                    Ok(Expr {
                        kind: ExprKind::Call {
                            func: name,
                            args,
                            style: CallStyle::Plain,
                        },
                        span,
                    })
                } else {
                    let span = name.span;
                    Ok(Expr {
                        kind: ExprKind::Name(name),
                        span,
                    })
                }
            }
            Tok::LParen => {
                self.bump();
                let e = self.expr()?;
                let close = self.expect(Tok::RParen)?;
                Ok(Expr {
                    kind: ExprKind::Paren(Box::new(e)),
                    span: t.span.to(close.span),
                })
            }
            Tok::LBracket => {
                self.bump();
                let mut stops = Vec::new();
                loop {
                    if self.peek() == Tok::RBracket && !stops.is_empty() {
                        break;
                    }
                    let pos = self.expr()?;
                    self.expect(Tok::Colon)?;
                    let val = self.expr()?;
                    stops.push((pos, val));
                    if self.eat(Tok::Comma).is_none() {
                        break;
                    }
                }
                let close = self.expect(Tok::RBracket)?;
                Ok(Expr {
                    kind: ExprKind::Stops(stops),
                    span: t.span.to(close.span),
                })
            }
            Tok::Str => Err(Diagnostic::error(
                "E0101",
                "string literals are only allowed as call and attribute arguments",
            )
            .at(t.span, "a string is not an expression")
            .note(
                "a string is a whole argument, as in `image(\"rock.png\")` or `#[doc(\"...\")]`",
            )),
            _ => Err(self.unexpected("an expression")),
        }
    }

    /// `( args )`; returns the args and the span of the closing paren.
    fn args(&mut self) -> PResult<(Vec<Arg>, Span)> {
        self.expect(Tok::LParen)?;
        let mut args = Vec::new();
        while self.peek() != Tok::RParen {
            let name = if self.peek() == Tok::Ident && self.peek_at(1) == Tok::Eq {
                let n = self.ident("an argument name")?;
                self.bump();
                Some(n)
            } else {
                None
            };
            // A string is a whole argument (`image("rock.png")`), never part
            // of an expression; the checker says where one is accepted.
            let t = self.toks[self.pos];
            let value = if t.tok == Tok::Str && matches!(self.peek_at(1), Tok::Comma | Tok::RParen)
            {
                self.bump();
                Expr {
                    kind: ExprKind::Str(unescape(self.text(t))),
                    span: t.span,
                }
            } else {
                self.expr()?
            };
            args.push(Arg { name, value });
            if self.eat(Tok::Comma).is_none() {
                break;
            }
        }
        let close = self.toks[self.pos];
        if close.tok != Tok::RParen {
            return Err(self.unexpected("`,` or `)`"));
        }
        self.bump();
        Ok((args, close.span))
    }
}

/// E0102: `#[...]` inside a block body, or with no statement after it.
fn attr_not_allowed(span: Span) -> Diagnostic {
    Diagnostic::error("E0102", "attribute not allowed here")
        .at(span, "attributes go before a top-level statement")
}

/// The value of a string token: quotes stripped, `\"` and `\\` unescaped. Invalid
/// escapes and a missing closing quote were already reported by the lexer.
fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().skip(1);
    while let Some(c) = chars.next() {
        match c {
            '"' => break,
            '\\' => match chars.next() {
                Some(e @ ('"' | '\\')) => out.push(e),
                Some(e) => {
                    out.push('\\');
                    out.push(e);
                }
                None => out.push('\\'),
            },
            c => out.push(c),
        }
    }
    out
}

fn binary(op: BinaryOp, lhs: Expr, rhs: Expr) -> Expr {
    let span = lhs.span.to(rhs.span);
    Expr {
        kind: ExprKind::Binary {
            op,
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
        },
        span,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(src: &str) -> Expr {
        let p = parse(&format!("let x = {src}"));
        assert!(p.diagnostics.is_empty(), "{:?}", p.diagnostics);
        p.file.stmts.into_iter().next().unwrap().value
    }

    fn call_name(e: &Expr) -> &str {
        match &e.kind {
            ExprKind::Call { func, .. } => &func.name,
            k => panic!("not a call: {k:?}"),
        }
    }

    #[test]
    fn pipes_desugar_to_calls() {
        let e = one("cells |> smoothstep(0.0, 0.6) |> invert");
        assert_eq!(call_name(&e), "invert");
        let ExprKind::Call { args, .. } = &e.kind else {
            unreachable!()
        };
        assert_eq!(call_name(&args[0].value), "smoothstep");
    }

    #[test]
    fn methods_and_swizzles() {
        let e = one("fbm(uv, freq=4).at(uv + q.xy * 0.02)");
        assert_eq!(call_name(&e), "at");
        let ExprKind::Call { args, style, .. } = &e.kind else {
            unreachable!()
        };
        assert_eq!(*style, CallStyle::Method { parens: true });
        assert_eq!(args.len(), 2);
        assert_eq!(args[0].value.span.len(), "fbm(uv, freq=4)".len());
    }

    #[test]
    fn precedence() {
        let e = one("1 + 2 * -3");
        let ExprKind::Binary { op, rhs, .. } = &e.kind else {
            unreachable!()
        };
        assert_eq!(*op, BinaryOp::Add);
        assert!(matches!(
            rhs.kind,
            ExprKind::Binary {
                op: BinaryOp::Mul,
                ..
            }
        ));
    }

    #[test]
    fn params_with_ranges() {
        let p = parse("param gap = 0.03 in 0.0..0.1\nparam rows: int = 8");
        assert!(p.diagnostics.is_empty());
        assert!(p.file.stmts[0].range.is_some());
        assert_eq!(p.file.stmts[1].ty.as_ref().unwrap().name, "int");
    }

    #[test]
    fn stops() {
        let e = one("gradient_map(h, [0.0: #1a1c2c, 0.5: #5d275d, 1.0: #ffcd75])");
        let ExprKind::Call { args, .. } = &e.kind else {
            unreachable!()
        };
        assert!(matches!(&args[1].value.kind, ExprKind::Stops(s) if s.len() == 3));
    }

    #[test]
    fn recovers_one_error_per_statement() {
        let p = parse("let a = (1 +\nlet b = 2\nout c = b ) )\nout d = b");
        assert_eq!(p.diagnostics.len(), 2, "{:?}", p.diagnostics);
        let names: Vec<_> = p.file.stmts.iter().map(|s| s.name.name.as_str()).collect();
        assert_eq!(names, ["b", "d"]);
    }

    fn clean(src: &str) -> File {
        let p = parse(src);
        assert!(p.diagnostics.is_empty(), "{:?}", p.diagnostics);
        p.file
    }

    fn codes(p: &Parsed) -> Vec<&'static str> {
        p.diagnostics.iter().map(|d| d.code).collect()
    }

    #[test]
    fn single_attribute() {
        let src = "#[pos(320, 120)]\nlet a = 1";
        let f = clean(src);
        let s = &f.stmts[0];
        assert_eq!(&src[s.span.range()], "let a = 1");
        assert_eq!(s.attrs.len(), 1);
        let a = &s.attrs[0];
        assert_eq!(a.name.name, "pos");
        assert_eq!(&src[a.span.range()], "pos(320, 120)");
        assert_eq!(&src[a.name.span.range()], "pos");
        let spans: Vec<&str> = a.args.iter().map(|x| &src[x.span().range()]).collect();
        assert_eq!(spans, ["320", "120"]);
        assert!(matches!(
            a.args[0],
            AttrArg::Expr(Expr {
                kind: ExprKind::Number {
                    value: 320.0,
                    is_int: true
                },
                ..
            })
        ));
        assert_eq!(s.attr_groups.len(), 1);
        assert_eq!(&src[s.attrs_span().unwrap().range()], "#[pos(320, 120)]");
        assert_eq!(&src[s.full_span().range()], src);
        assert!(s.attr("pos").is_some() && s.attr("preview").is_none());
    }

    #[test]
    fn stacked_groups_and_arg_kinds() {
        let src = "// c\n#[pos(-40, 8), preview]\n  #[color(#ffb000)]\n#[doc(\"the \\\"brick\\\" mask\"), collapsed,]\nout height = 1";
        let f = clean(src);
        let s = &f.stmts[0];
        let names: Vec<&str> = s.attrs.iter().map(|a| a.name.name.as_str()).collect();
        assert_eq!(names, ["pos", "preview", "color", "doc", "collapsed"]);
        let groups: Vec<&str> = s.attr_groups.iter().map(|g| &src[g.range()]).collect();
        assert_eq!(
            groups,
            [
                "#[pos(-40, 8), preview]",
                "#[color(#ffb000)]",
                "#[doc(\"the \\\"brick\\\" mask\"), collapsed,]"
            ]
        );
        let AttrArg::Expr(neg) = &s.attrs[0].args[0] else {
            panic!()
        };
        assert!(matches!(neg.kind, ExprKind::Neg(_)));
        assert_eq!(&src[neg.span.range()], "-40");
        assert!(s.attrs[1].args.is_empty());
        assert_eq!(&src[s.attrs[1].span.range()], "preview");
        let AttrArg::Expr(c) = &s.attrs[2].args[0] else {
            panic!()
        };
        assert!(matches!(c.kind, ExprKind::Color(_)));
        let AttrArg::Str(text, span) = &s.attrs[3].args[0] else {
            panic!()
        };
        assert_eq!(text, "the \"brick\" mask");
        assert_eq!(&src[span.range()], "\"the \\\"brick\\\" mask\"");
        assert_eq!(&src[s.span.range()], "out height = 1");
    }

    #[test]
    fn trailing_commas_and_empty_parens() {
        let f = clean("#[pos(1, 2,), a(), b,]\nset seed = 3");
        let a = &f.stmts[0].attrs;
        assert_eq!(a.len(), 3);
        assert_eq!(a[0].args.len(), 2);
        assert!(a[1].args.is_empty() && a[2].args.is_empty());
    }

    #[test]
    fn attributes_on_every_statement_kind() {
        let src = "#[a]\nparam p: int = 4 in 1..8\n#[b(1)] let l = p\n#[c]\nout o = l\n#[d] set seed = 1\nlet plain = 2";
        let f = clean(src);
        let got: Vec<(StmtKind, Vec<&str>)> = f
            .stmts
            .iter()
            .map(|s| {
                (
                    s.kind,
                    s.attrs.iter().map(|a| a.name.name.as_str()).collect(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                (StmtKind::Param, vec!["a"]),
                (StmtKind::Let, vec!["b"]),
                (StmtKind::Out, vec!["c"]),
                (StmtKind::Set, vec!["d"]),
                (StmtKind::Let, vec![]),
            ]
        );
        // `#[` ends the previous statement, like a keyword does.
        assert_eq!(&src[f.stmts[0].span.range()], "param p: int = 4 in 1..8");
        assert!(f.stmts[4].attr_groups.is_empty() && f.stmts[4].attrs_span().is_none());
    }

    #[test]
    fn missing_close_bracket_recovers() {
        let p = parse("#[pos(1, 2)\nlet a = 1\nlet b = 2");
        assert_eq!(codes(&p), ["E0101"]);
        assert!(p.diagnostics[0].message.contains("expected `,` or `]`"));
        let names: Vec<_> = p.file.stmts.iter().map(|s| s.name.name.as_str()).collect();
        assert_eq!(names, ["a", "b"]);

        // Missing `)`: one error; the rest of the file, attributes included, survives.
        let p = parse("#[pos(1, 2]\nlet a = 1\n#[pos(3, 4)]\nlet b = 2");
        assert_eq!(codes(&p), ["E0101"], "{:?}", p.diagnostics);
        assert!(p.diagnostics[0].message.contains("expected `,` or `)`"));
        assert_eq!(p.file.stmts.len(), 2);
        assert_eq!(p.file.stmts[1].attrs[0].name.name, "pos");

        // Malformed attributes: empty group, non-name, junk.
        for src in [
            "#[]\nlet a = 1",
            "#[3]\nlet a = 1",
            "#[a b]\nlet a = 1",
            "#[a(=)]\nlet a = 1",
        ] {
            let p = parse(&format!("{src}\nout o = a"));
            assert_eq!(codes(&p), ["E0101"], "{src}: {:?}", p.diagnostics);
            assert_eq!(p.file.stmts.last().unwrap().name.name, "o", "{src}");
        }
    }

    #[test]
    fn attributes_without_a_statement() {
        let p = parse("let a = 1\n#[pos(0, 0)]\n");
        assert_eq!(codes(&p), ["E0102"]);
        let d = &p.diagnostics[0];
        assert_eq!(d.message, "attribute not allowed here");
        let primary = d.primary.as_ref().unwrap();
        assert_eq!(primary.span, Span::new(10, 22));
        assert_eq!(
            primary.message,
            "attributes go before a top-level statement"
        );
        assert_eq!(p.file.stmts.len(), 1);

        let p = parse("#[pos(0, 0)] a = 1\nlet b = 2");
        assert_eq!(codes(&p), ["E0102"]);
        assert_eq!(
            p.diagnostics[0].secondary[0].message,
            "expected a statement, found identifier"
        );
        assert_eq!(p.file.stmts.len(), 1);
        assert!(p.file.stmts[0].attrs.is_empty());
    }

    #[test]
    fn strings_only_as_arguments() {
        let p = parse(
            "let a = \"hello\"\nlet b = f(\"x\" + 1)\nlet d = f(\"x\", p=\"y\")\n#[doc(\"ok\")]\nlet c = 1",
        );
        assert_eq!(codes(&p), ["E0101", "E0101"]);
        for d in &p.diagnostics {
            assert_eq!(
                d.message,
                "string literals are only allowed as call and attribute arguments"
            );
        }
        assert_eq!(p.file.stmts.len(), 2);
        assert_eq!(p.file.stmts[0].name.name, "d");
        let ExprKind::Call { args, .. } = &p.file.stmts[0].value.kind else {
            panic!("a call");
        };
        assert!(matches!(&args[0].value.kind, ExprKind::Str(s) if s == "x"));
        assert!(matches!(&args[1].value.kind, ExprKind::Str(s) if s == "y"));
        assert_eq!(p.file.stmts[1].name.name, "c");
        // A string as an attribute *name* is also rejected.
        assert_eq!(codes(&parse("#[\"x\"]\nlet a = 1")), ["E0101"]);
    }

    #[test]
    fn flat_examples_have_no_attributes() {
        // The flat examples predate attributes and blocks: they must parse exactly
        // as before, with every statement found (one per statement keyword) and
        // no attributes. Block-form examples (`*_blocks.isoline`) are laid out
        // for the editor, so they have both; examples with `fn`s (#68) may
        // have `#[doc]` and body `let`s. A flat example may document its
        // params with `#[doc]` and pick its `#[preview]` (the logo does), but
        // carries no editor layout such as `#[pos]`.
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
        for e in std::fs::read_dir(dir).unwrap() {
            let path = e.unwrap().path();
            let src = std::fs::read_to_string(&path).unwrap();
            let f = clean(&src);
            if f.stmts.iter().any(|s| s.kind == StmtKind::Block) {
                assert!(path.to_string_lossy().ends_with("_blocks.isoline"));
                continue;
            }
            if f.stmts.iter().any(|s| s.kind == StmtKind::Fn) {
                continue;
            }
            let keywords = lex(&src)
                .tokens
                .iter()
                .filter(|t| t.tok.is_stmt_keyword())
                .count();
            assert_eq!(f.stmts.len(), keywords, "{}", path.display());
            for s in &f.stmts {
                let names: Vec<&str> = s.attrs.iter().map(|a| a.name.name.as_str()).collect();
                assert!(
                    names.iter().all(|n| ["doc", "preview"].contains(n)),
                    "{}: {names:?}",
                    path.display()
                );
                if s.attrs.is_empty() {
                    assert!(s.attr_groups.is_empty());
                    assert_eq!(s.full_span(), s.span);
                }
                assert!(src[s.span.range()].starts_with(s.kind.keyword()));
            }
        }
    }

    // ---- blocks (docs/reference/language.md) ----

    fn block_of(f: &File, name: &str) -> (Stmt, Block) {
        let s = f.stmts.iter().find(|s| s.name.name == name).unwrap();
        assert_eq!(s.kind, StmtKind::Block);
        (s.clone(), (**s.block.as_ref().unwrap()).clone())
    }

    fn names(f: &File) -> Vec<&str> {
        f.stmts.iter().map(|s| s.name.name.as_str()).collect()
    }

    const MASK: &str = "#[pos(320, 120), preview]\nblock mask(d: sdf = shape, soft: float = 0.004) -> m: float {\n    d |> fill(soft=soft)\n}\nout o = mask";

    #[test]
    fn single_output_block() {
        let src = MASK;
        let f = clean(src);
        assert_eq!(names(&f), ["mask", "o"]);
        let (s, b) = block_of(&f, "mask");
        let t = |sp: Span| &src[sp.range()];
        assert_eq!(s.ty, None);
        assert!(matches!(s.value.kind, ExprKind::Error) && s.value.span.is_empty());
        assert_eq!(s.attrs.len(), 2);
        assert_eq!(t(s.attrs_span().unwrap()), "#[pos(320, 120), preview]");
        assert!(t(s.span).starts_with("block mask(") && t(s.span).ends_with("soft)\n}"));
        assert_eq!(t(s.full_span()), &src[..src.find("\nout").unwrap()]);
        assert_eq!(
            t(b.header),
            "block mask(d: sdf = shape, soft: float = 0.004) -> m: float"
        );
        assert_eq!(t(b.inputs_span), "(d: sdf = shape, soft: float = 0.004)");
        assert_eq!(t(b.arrow), "->");
        assert_eq!(t(b.outputs_span), "m: float");
        assert!(!b.outputs_parens);
        assert_eq!(t(b.body), "{\n    d |> fill(soft=soft)\n}");
        let ins: Vec<(&str, &str, &str, &str)> = b
            .inputs
            .iter()
            .map(|i| {
                (
                    t(i.span),
                    t(i.name.span),
                    t(i.ty.as_ref().unwrap().span),
                    t(i.binding.as_ref().unwrap().span),
                )
            })
            .collect();
        assert_eq!(
            ins,
            [
                ("d: sdf = shape", "d", "sdf", "shape"),
                ("soft: float = 0.004", "soft", "float", "0.004")
            ]
        );
        assert_eq!(b.outputs.len(), 1);
        assert_eq!(t(b.outputs[0].span), "m: float");
        assert_eq!(b.output("m").unwrap().ty.as_ref().unwrap().name, "float");
        assert!(b.lets.is_empty());
        let TailKind::Expr(e) = &b.tail.kind else {
            panic!("{:?}", b.tail)
        };
        assert_eq!(call_name(e), "fill");
        assert_eq!(t(b.tail.span), "d |> fill(soft=soft)");
    }

    #[test]
    fn multi_output_block_with_lets_and_named_tail() {
        let src = "param scale: int = 6\nblock terrain(\n    freq: int = scale,\n    sea: float = 0.45,\n    sharp,\n) -> (height: float, coast,) {\n    let h = ridged(uv, freq=freq, octaves=5)\n    let c: float = h |> smoothstep(sea - sharp, sea + sharp)\n    (height: h, coast: c,)\n}\nlet warped = terrain.height.at(uv + 0.1)";
        let f = clean(src);
        assert_eq!(names(&f), ["scale", "terrain", "warped"]);
        let (_, b) = block_of(&f, "terrain");
        let t = |sp: Span| &src[sp.range()];
        assert!(b.outputs_parens);
        assert_eq!(t(b.outputs_span), "(height: float, coast,)");
        let outs: Vec<(&str, Option<&str>)> = b
            .outputs
            .iter()
            .map(|o| (t(o.span), o.ty.as_ref().map(|t| t.name.as_str())))
            .collect();
        assert_eq!(outs, [("height: float", Some("float")), ("coast", None)]);
        // An unconnected input has neither type nor binding.
        let sharp = &b.inputs[2];
        assert!(sharp.ty.is_none() && sharp.binding.is_none());
        assert_eq!(t(sharp.span), "sharp");
        let lets: Vec<&str> = b.lets.iter().map(|l| t(l.span)).collect();
        assert_eq!(
            lets,
            [
                "let h = ridged(uv, freq=freq, octaves=5)",
                "let c: float = h |> smoothstep(sea - sharp, sea + sharp)"
            ]
        );
        assert!(
            b.lets
                .iter()
                .all(|l| l.kind == StmtKind::Let && l.block.is_none())
        );
        let TailKind::Named(entries) = &b.tail.kind else {
            panic!()
        };
        assert_eq!(t(b.tail.span), "(height: h, coast: c,)");
        let e: Vec<(&str, &str)> = entries
            .iter()
            .map(|e| (t(e.name.span), t(e.span)))
            .collect();
        assert_eq!(e, [("height", "height: h"), ("coast", "coast: c")]);
    }

    #[test]
    fn output_list_forms() {
        // `-> m`, `-> (m)`, a one-entry named tail, no inputs.
        let f = clean(
            "block a() -> m { 1 }\nblock b() -> (m: float) { (m: 2) }\nblock c(x,) -> m: sdf { x }",
        );
        let (_, a) = block_of(&f, "a");
        assert!(a.inputs.is_empty() && !a.outputs_parens);
        let (_, b) = block_of(&f, "b");
        assert!(b.outputs_parens && b.outputs.len() == 1);
        assert!(matches!(&b.tail.kind, TailKind::Named(e) if e.len() == 1));
        let (_, c) = block_of(&f, "c");
        assert_eq!(c.inputs.len(), 1);
    }

    #[test]
    fn paren_ident_colon_never_continues_an_expression() {
        // Without the rule, each of these would read the tail as call arguments.
        for (value, func) in [
            ("n |> invert", "invert"),
            ("smoothstep(n, 0, 1).sin", "sin"),
            ("f", ""),
        ] {
            let src = format!(
                "block t(n = 1) -> (height, mask) {{\n    let h = {value}\n    (height: h, mask: h)\n}}"
            );
            let f = clean(&src);
            let (_, b) = block_of(&f, "t");
            assert_eq!(&src[b.lets[0].value.span.range()], value);
            if !func.is_empty() {
                assert_eq!(call_name(&b.lets[0].value), func);
            }
            assert!(matches!(&b.tail.kind, TailKind::Named(e) if e.len() == 2));
        }
        // A parenthesised expression after a `let` whose value ends in a number
        // cannot be absorbed: `(b + chip) |> round(0.01)` is the tail (docs/reference/language.md).
        let f = clean(
            "block s(b = 1) -> s {\n    let chip = fbm(uv, freq=16, octaves=4) * 0.04\n    (b + chip) |> round(0.01)\n}",
        );
        let (_, b) = block_of(&f, "s");
        assert_eq!(b.lets.len(), 1);
        assert!(matches!(&b.tail.kind, TailKind::Expr(e) if call_name(e) == "round"));
    }

    #[test]
    fn e0103_missing_tail() {
        for src in [
            "block m(d = 1) -> m { }",
            "block m(d = 1) -> m {\n    let a = d\n}",
        ] {
            let p = parse(&format!("{src}\nout o = 1"));
            assert_eq!(codes(&p), ["E0103"], "{src}");
            let d = &p.diagnostics[0];
            assert_eq!(d.message, "block `m` has no output expression");
            let primary = d.primary.as_ref().unwrap();
            assert_eq!(primary.message, "expected an expression before `}`");
            assert_eq!(primary.span.len(), 1);
            assert!(d.notes.is_empty(), "{src}: {:?}", d.notes);
            // The block and the rest of the file survive.
            assert_eq!(names(&p.file), ["m", "o"]);
            assert!(matches!(
                p.file.stmts[0].block.as_ref().unwrap().tail.kind,
                TailKind::Error
            ));
        }
        // Greedy lets: a tail on its own line starting with `-` or `(` is read as
        // part of the last `let`, and the note says so.
        for (body, absorbed) in [
            ("let a = d\n    -d", "d\n    -d"),
            ("let a = d |> f\n    (d)", "d |> f\n    (d)"),
        ] {
            let src = format!("block m(d = 1) -> m {{\n    {body}\n}}\nlet next = 1");
            let p = parse(&src);
            assert_eq!(codes(&p), ["E0103"], "{body}");
            assert_eq!(
                p.diagnostics[0].notes,
                [
                    "the last line was read as part of `let a = …`; bind the output to a `let` and end the body with its name"
                ]
            );
            let (_, b) = block_of(&p.file, "m");
            assert_eq!(&src[b.lets[0].value.span.range()], absorbed);
            assert_eq!(names(&p.file), ["m", "next"]);
        }
    }

    #[test]
    fn e0102_attributes_inside_a_body() {
        let src = "block m(d = 1) -> m {\n    #[pos(1, 2)]\n    let a = d\n    #[preview] a\n}\nout o = m";
        let p = parse(src);
        assert_eq!(codes(&p), ["E0102", "E0102"]);
        let d = &p.diagnostics[0];
        assert_eq!(d.message, "attribute not allowed here");
        let primary = d.primary.as_ref().unwrap();
        assert_eq!(&src[primary.span.range()], "#[pos(1, 2)]");
        assert_eq!(
            primary.message,
            "attributes go before a top-level statement"
        );
        // The body is still parsed around them.
        let (_, b) = block_of(&p.file, "m");
        assert_eq!(b.lets.len(), 1);
        assert!(matches!(&b.tail.kind, TailKind::Expr(e) if e.span.len() == 1));
        assert_eq!(names(&p.file), ["m", "o"]);
    }

    #[test]
    fn e0101_statements_inside_a_body() {
        for kw in [
            "param p = 1",
            "out p = 1",
            "set seed = 1",
            "block p() -> q { 1 }",
        ] {
            let src = format!(
                "block m(d = 1) -> m {{\n    let a = d\n    {kw}\n    let b = a\n    b\n}}\nout o = m"
            );
            let p = parse(&src);
            assert_eq!(codes(&p), ["E0101"], "{kw}: {:?}", p.diagnostics);
            assert!(
                p.diagnostics[0]
                    .message
                    .starts_with("expected `let` or the block's output expression, found"),
                "{}",
                p.diagnostics[0].message
            );
            let (_, b) = block_of(&p.file, "m");
            if !kw.starts_with("block") {
                let lets: Vec<&str> = b.lets.iter().map(|l| l.name.name.as_str()).collect();
                assert_eq!(lets, ["a", "b"], "{kw}");
                assert!(matches!(b.tail.kind, TailKind::Expr(_)));
            }
            assert_eq!(names(&p.file).last(), Some(&"o"), "{kw}");
        }
    }

    #[test]
    fn malformed_headers_skip_their_body() {
        for header in [
            "block (d = 1) -> m",
            "block m d = 1) -> m",
            "block m(d e) -> m",
            "block m(d = ) -> m",
            "block m(d: = 1) -> m",
            "block m(d = 1) m",
            "block m(d = 1) -> ()",
            "block m(d = 1) -> (a b)",
            "block m(d = 1) -> m:",
            "block m(d = 1) -> m n",
        ] {
            let src = format!("{header} {{\n    let a = d\n    a\n}}\nlet next = 1\nout o = next");
            let p = parse(&src);
            assert_eq!(codes(&p), ["E0101"], "{header}: {:?}", p.diagnostics);
            // The body's `let a` is not read as a top-level statement.
            assert_eq!(names(&p.file), ["next", "o"], "{header}");
        }
        let p = parse("block m(d = 1) { d }\nout o = 1");
        assert!(p.diagnostics[0].message.contains("expected `->`"));
    }

    #[test]
    fn errors_inside_a_body_keep_the_block() {
        // A broken `let` recovers at the next `let`.
        let src = "block m(d = 1) -> m {\n    let = 3\n    let a = d\n    a\n}\nout o = m";
        let p = parse(src);
        assert_eq!(codes(&p), ["E0101"]);
        let (_, b) = block_of(&p.file, "m");
        assert_eq!(b.lets.len(), 1);
        assert!(matches!(b.tail.kind, TailKind::Expr(_)));
        assert_eq!(names(&p.file), ["m", "o"]);

        // A broken tail recovers at the `}`.
        let p = parse("block m(d = 1) -> m {\n    d +* 2\n}\nout o = m");
        assert_eq!(codes(&p), ["E0101"]);
        assert_eq!(names(&p.file), ["m", "o"]);
        let (s, b) = block_of(&p.file, "m");
        assert!(matches!(b.tail.kind, TailKind::Error));
        assert_eq!(b.body.end, s.span.end);

        // Junk after the tail.
        let p = parse("block m(d = 1) -> m {\n    d\n    let x = 2\n    3\n}\nout o = m");
        assert_eq!(codes(&p), ["E0101"]);
        assert!(p.diagnostics[0].message.contains("expected `}`"));
        assert_eq!(names(&p.file), ["m", "o"]);
    }

    #[test]
    fn unclosed_bodies_do_not_lose_the_rest_of_the_file() {
        // Missing `}` after the tail.
        let p = parse("block m(d = 1) -> m {\n    d\nout o = m\nlet z = 1");
        assert_eq!(codes(&p), ["E0101"]);
        assert_eq!(names(&p.file), ["m", "o", "z"]);
        // Missing `}` and tail: the next top-level statement is still found.
        let p = parse("block m(d = 1) -> m {\n    let a = d\nout o = m\nlet z = 1");
        assert_eq!(codes(&p), ["E0101"]);
        assert_eq!(names(&p.file), ["m", "o", "z"]);
        // Missing `}` before the next block, with an error inside the body.
        let p = parse(
            "block m(d = 1) -> m {\n    let a = = d\n    a\nblock n(e = 1) -> n { e }\nout o = n",
        );
        assert_eq!(codes(&p), ["E0101"]);
        assert_eq!(names(&p.file), ["m", "n", "o"]);
        // At the end of the file.
        for src in [
            "block m(d = 1) -> m {",
            "block m(d = 1) -> m {\n    d",
            "block m(",
        ] {
            let p = parse(src);
            assert_eq!(codes(&p), ["E0101"], "{src}");
        }
    }

    #[test]
    fn spec_worked_examples_parse() {
        let bricks = "param rows: int = 8\nparam cols: int = 4\nparam gap       = 0.03 in 0.0..0.1\n\nset seed = 7\n\n#[pos(40, 80), doc(\"Chipped brick distance field\")]\nblock shape(rows: int = rows, cols: int = cols, gap: float = gap) -> s: sdf {\n    let b    = bricks(uv, rows=rows, cols=cols, offset=0.5, gap=gap)\n    let chip = fbm(uv, freq=16, octaves=4) * 0.04\n    (b + chip) |> round(0.01)\n}\n\n#[pos(320, 80), preview]\nblock mask(d: sdf = shape, soft: float = 0.004) -> m: float {\n    d |> fill(soft=soft)\n}\n\nlet height = mask * (0.85 + 0.15 * perlin(uv, freq=24))\nout height = height";
        let f = clean(bricks);
        assert_eq!(
            names(&f),
            [
                "rows", "cols", "gap", "seed", "shape", "mask", "height", "height"
            ]
        );
        assert_eq!(block_of(&f, "shape").1.lets.len(), 2);
        assert_eq!(block_of(&f, "shape").0.attr("doc").unwrap().args.len(), 1);
    }

    #[test]
    fn spans_are_accurate() {
        let src = "let x = foo(a, k = 2)";
        let p = parse(src);
        let e = &p.file.stmts[0].value;
        assert_eq!(&src[e.span.range()], "foo(a, k = 2)");
        let ExprKind::Call { args, .. } = &e.kind else {
            unreachable!()
        };
        assert_eq!(&src[args[1].name.as_ref().unwrap().span.range()], "k");
    }

    // ---- statement-level recovery (#49) -----------------------------------

    /// Every token lies in exactly one statement (attributes included) or
    /// error item, and the error items are in order.
    fn covered(src: &str, p: &Parsed) {
        let pieces: Vec<Span> = {
            let mut v: Vec<Span> = p.file.stmts.iter().map(|s| s.full_span()).collect();
            v.extend(p.file.errors.iter().map(|e| e.span));
            v
        };
        for t in lex(src).tokens.iter().filter(|t| t.tok != Tok::Eof) {
            let n = pieces
                .iter()
                .filter(|s| s.start <= t.span.start && t.span.end <= s.end)
                .count();
            assert_eq!(n, 1, "{src:?}: `{}` in {n} pieces", &src[t.span.range()]);
        }
        for e in &p.file.errors {
            assert!(p.diagnostics[e.diagnostic].is_error());
            if e.at > 0 {
                assert!(p.file.stmts[e.at - 1].span.end <= e.span.start);
            }
            if let Some(next) = p.file.stmts.get(e.at) {
                assert!(e.span.end <= next.full_span().start);
            }
        }
    }

    #[test]
    fn broken_statements_become_error_items() {
        let src = "let a = 1\n#[pos(20, -40)]\nlet b = (2 +\nout o = a\n";
        let p = parse(src);
        assert_eq!(codes(&p), ["E0101"]);
        assert_eq!(names(&p.file), ["a", "o"]);
        let [e] = p.file.errors.as_slice() else {
            panic!("{:?}", p.file.errors)
        };
        assert_eq!(&src[e.span.range()], "#[pos(20, -40)]\nlet b = (2 +");
        assert_eq!(e.kind, Some(StmtKind::Let));
        assert_eq!(e.name.as_ref().unwrap().name, "b");
        assert_eq!(e.attrs[0].name.name, "pos");
        assert_eq!(&src[e.attr_groups[0].range()], "#[pos(20, -40)]");
        assert_eq!(e.at, 1);
        assert_eq!(e.diagnostic, 0);
        assert!(!p.file.unrecovered);
        covered(src, &p);

        // No keyword: no kind, no name. Broken attributes are not kept.
        let p = parse("3 + 4\nlet a = 1");
        assert_eq!(p.file.errors[0].kind, None);
        assert_eq!(p.file.errors[0].name, None);
        assert_eq!(names(&p.file), ["a"]);
        let p = parse("#[pos(1, ]\nlet a = 1");
        assert!(p.file.errors[0].attrs.is_empty());
        assert_eq!(p.file.errors[0].kind, None);

        // A malformed block header: the item covers the block, body included.
        let src = "block m(d = ) -> m {\n    let a = d\n    a\n}\nout o = 1";
        let p = parse(src);
        assert_eq!(p.file.errors[0].kind, Some(StmtKind::Block));
        assert!(src[p.file.errors[0].span.range()].ends_with('}'));
        covered(src, &p);
    }

    #[test]
    fn recovery_resumes_at_a_keyword_that_starts_a_line() {
        // `out` inside the broken call does not start a statement: one error,
        // not a second one for `out=3)`.
        let p = parse("let a = fbm(uv, out=3)\nout x = a");
        assert_eq!(codes(&p), ["E0101"], "{:?}", p.diagnostics);
        assert_eq!(names(&p.file), ["x"]);
        assert_eq!(p.file.errors.len(), 1);
        // Braces opened while skipping hide what is inside them.
        let src = "blok m(d = 1) -> m {\n    let a = d\n    a\n}\nout o = m";
        let p = parse(src);
        assert_eq!(codes(&p), ["E0101"], "{:?}", p.diagnostics);
        assert_eq!(names(&p.file), ["o"]);
        assert!(!p.file.unrecovered);
        covered(src, &p);
        // ... but a `block` always starts a statement.
        let p = parse("let a = {\nblock b(d = 1) -> b { d }\nout o = b");
        assert_eq!(names(&p.file), ["b", "o"]);
        assert!(!p.file.unrecovered);
    }

    #[test]
    fn unrecovered_when_something_may_be_misread() {
        // A `{` never closed: the statements it hid are read anyway.
        let p = parse("let a = {\nlet b = 1\nout o = b");
        assert!(p.file.unrecovered);
        assert_eq!(names(&p.file), ["b", "o"]);
        assert_eq!(codes(&p), ["E0101"]);
        // ... at the end of the file nothing was hidden.
        assert!(!parse("let b = 1\nlet a = {").file.unrecovered);
        // An unclosed body that takes in a top-level `let`.
        for src in [
            "block m(d = 1) -> m {\n    let a = d\nlet z = 1\nout o = m",
            "block m(d = 1) -> m {\n    let a = d\nlet z = 1",
            "block m(d = 1) -> m {\n    d\nlet z = 1\nout o = m",
        ] {
            let p = parse(src);
            assert!(p.file.unrecovered, "{src}");
            assert_eq!(codes(&p)[0], "E0101", "{src}");
        }
        // Unclosed, but nothing taken in: recovered.
        for src in [
            "block m(d = 1) -> m {\n    d\nout o = m\nlet z = 1",
            "block m(d = 1) -> m {\n    let a = d\nout o = m",
            "block m(d = 1) -> m {\n    let a = d\n",
        ] {
            assert!(!parse(src).file.unrecovered, "{src}");
        }
    }

    #[test]
    fn valid_files_have_no_error_items() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
        for e in std::fs::read_dir(dir).unwrap() {
            let src = std::fs::read_to_string(e.unwrap().path()).unwrap();
            let f = clean(&src);
            assert!(f.errors.is_empty() && !f.unrecovered);
        }
    }

    #[test]
    fn every_token_is_covered_after_recovery() {
        for src in [
            "let a = (1 +\nlet b = 2\nout c = b ) )\nout d = b",
            "#[pos(1, 2)\nlet a = 1\nlet b = 2",
            "let a = 1\n#[pos(0, 0)]\n",
            "#[pos(0, 0)] a = 1\nlet b = 2",
            "} } let\nlet a = 1 2 3\nout o = a",
            "block m(d = 1) -> m {\n    let = 3\n    let a = d\n    a\n}\nout o = m",
            "block m(d = 1) -> m {\n    d\nout o = m\nlet z = 1",
            "blok m(d = 1) -> m {\n    let a = d\n    a\n}\nout o = m",
        ] {
            let p = parse(src);
            assert!(!p.diagnostics.is_empty(), "{src}");
            covered(src, &p);
        }
    }
}
