//! Recursive-descent parser. Recovers at statement keywords so that one typo
//! produces one error.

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
        if p.peek().is_stmt_keyword() {
            match p.stmt() {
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

    /// Skip to the next statement keyword.
    fn recover(&mut self) {
        while self.peek() != Tok::Eof && !self.peek().is_stmt_keyword() {
            self.pos += 1;
        }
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
        if !self.peek().is_stmt_keyword() && self.peek() != Tok::Eof {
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
