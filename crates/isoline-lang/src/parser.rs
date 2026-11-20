//! Recursive-descent parser. Recovers at statement keywords (and `#[`, which
//! starts a statement's attributes) so that one typo produces one error.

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
    };
    let mut stmts = Vec::new();
    while p.peek() != Tok::Eof {
        if p.peek().starts_item() {
            match p.item() {
                Ok(s) => stmts.push(s),
                Err(d) => {
                    p.diags.push(d);
                    p.recover();
                }
            }
        } else {
            let t = p.toks[p.pos];
            p.diags.push(
                Diagnostic::error(
                    "E0101",
                    format!("expected a statement, found {}", t.tok.describe()),
                )
                .at(
                    t.span,
                    "statements start with `param`, `let`, `out` or `set`",
                ),
            );
            p.pos += 1;
            p.recover();
        }
    }
    Parsed {
        file: File {
            stmts,
            comments: lexed.comments,
        },
        diagnostics: p.diags,
    }
}

type PResult<T> = Result<T, Diagnostic>;

struct Parser<'a> {
    src: &'a str,
    toks: Vec<Token>,
    pos: usize,
    diags: Vec<Diagnostic>,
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

    /// Skip to the next statement keyword or `#[`.
    fn recover(&mut self) {
        while self.peek() != Tok::Eof && !self.peek().starts_item() {
            self.pos += 1;
        }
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
        if !self.peek().is_stmt_keyword() {
            let groups = attr_groups[0].to(*attr_groups.last().unwrap());
            let d = if self.peek() == Tok::Eof {
                Diagnostic::error("E0101", "attributes must be followed by a statement")
                    .at(groups, "these attributes are not attached to a statement")
            } else {
                self.unexpected("a statement after the attributes")
                    .with(groups, "attributes must be followed by a statement")
            };
            return Err(d);
        }
        let mut stmt = self.stmt()?;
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
        let end = self.toks[self.pos.saturating_sub(1)].span;
        if !self.peek().starts_item() && self.peek() != Tok::Eof {
            let mut d = self.unexpected("the end of the statement");
            if self.peek() == Tok::In && kind != StmtKind::Param {
                d = d.note("ranges (`in LO..HI`) are only allowed on `param`");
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
        })
    }

    fn expr(&mut self) -> PResult<Expr> {
        let mut lhs = self.additive()?;
        while self.eat(Tok::Pipe).is_some() {
            let func = self.ident("a function name after `|>`")?;
            let (mut args, parens, end) = if self.peek() == Tok::LParen {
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
            if self.peek() == Tok::LParen {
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
                if self.peek() == Tok::LParen {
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
                "string literals are only allowed as attribute arguments",
            )
            .at(t.span, "a string is not an expression")
            .note("attributes look like `#[doc(\"...\")]`, on the line above a statement")),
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
            let value = self.expr()?;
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
        assert_eq!(codes(&p), ["E0101"]);
        assert!(
            p.diagnostics[0]
                .message
                .contains("must be followed by a statement")
        );
        assert_eq!(
            p.diagnostics[0].primary.as_ref().unwrap().span,
            Span::new(10, 22)
        );
        assert_eq!(p.file.stmts.len(), 1);

        let p = parse("#[pos(0, 0)] a = 1\nlet b = 2");
        assert_eq!(codes(&p), ["E0101"]);
        assert!(
            p.diagnostics[0]
                .message
                .contains("a statement after the attributes")
        );
        assert_eq!(p.file.stmts.len(), 1);
        assert!(p.file.stmts[0].attrs.is_empty());
    }

    #[test]
    fn strings_only_in_attributes() {
        let p = parse("let a = \"hello\"\nlet b = f(\"x\")\n#[doc(\"ok\")]\nlet c = 1");
        assert_eq!(codes(&p), ["E0101", "E0101"]);
        for d in &p.diagnostics {
            assert_eq!(
                d.message,
                "string literals are only allowed as attribute arguments"
            );
        }
        assert_eq!(p.file.stmts.len(), 1);
        assert_eq!(p.file.stmts[0].name.name, "c");
        // A string as an attribute *name* is also rejected.
        assert_eq!(codes(&parse("#[\"x\"]\nlet a = 1")), ["E0101"]);
    }

    #[test]
    fn examples_have_no_attributes() {
        // The examples predate attributes: they must parse exactly as before, with
        // every statement found (one per statement keyword) and no attributes.
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
        for e in std::fs::read_dir(dir).unwrap() {
            let path = e.unwrap().path();
            let src = std::fs::read_to_string(&path).unwrap();
            let f = clean(&src);
            let keywords = lex(&src)
                .tokens
                .iter()
                .filter(|t| t.tok.is_stmt_keyword())
                .count();
            assert_eq!(f.stmts.len(), keywords, "{}", path.display());
            for s in &f.stmts {
                assert!(s.attrs.is_empty() && s.attr_groups.is_empty());
                assert_eq!(s.full_span(), s.span);
                assert!(src[s.span.range()].starts_with(s.kind.keyword()));
            }
        }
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
}
