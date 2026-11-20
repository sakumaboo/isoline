//! `isoline fmt`: canonical formatting (docs/DESIGN.md §5.6).
//!
//! - one statement per line; `=` aligned within a block of consecutive statements
//!   (a blank line or a comment line ends the block);
//! - single spaces around binary operators and `|>`, `, ` between arguments,
//!   `name=value` for named arguments;
//! - a `|>` chain is broken one call per line when the line would exceed
//!   [`MAX_WIDTH`] columns;
//! - comments are preserved: own-line comments stay on their own lines, trailing
//!   comments stay after their statement, and a statement with a comment *inside*
//!   it is kept verbatim;
//! - runs of blank lines collapse to one; the file ends with one newline.
//!
//! Literals (numbers, colours) are copied from the source, never re-printed, so
//! formatting cannot change a value. The output is idempotent (tested).

use crate::ast::{CallStyle, Expr, ExprKind, File, Stmt};
use crate::diag::{Diagnostic, Severity, Span};

pub const MAX_WIDTH: usize = 90;
const INDENT: &str = "    ";

/// Format `src`. Fails (returning the errors) if the file does not parse.
pub fn format(src: &str) -> Result<String, Vec<Diagnostic>> {
    let parsed = crate::parser::parse(src);
    let errors: Vec<Diagnostic> = parsed
        .diagnostics
        .into_iter()
        .filter(|d| d.severity == Severity::Error)
        .collect();
    if !errors.is_empty() {
        return Err(errors);
    }
    Ok(Printer { src }.file(&parsed.file))
}

enum Item<'a> {
    Stmt {
        stmt: &'a Stmt,
        trailing: Option<Span>,
        verbatim: bool,
    },
    Comment(Span),
}

impl Item<'_> {
    fn start(&self) -> u32 {
        match self {
            Item::Stmt { stmt, .. } => stmt.span.start,
            Item::Comment(c) => c.start,
        }
    }
    fn end(&self) -> u32 {
        match self {
            Item::Stmt { stmt, trailing, .. } => trailing.map_or(stmt.span.end, |c| c.end),
            Item::Comment(c) => c.end,
        }
    }
}

struct Printer<'s> {
    src: &'s str,
}

impl Printer<'_> {
    fn text(&self, s: Span) -> &str {
        &self.src[s.range()]
    }

    fn file(&self, f: &File) -> String {
        // Interleave statements and comments in source order.
        let mut items: Vec<Item> = Vec::new();
        let mut comments = f.comments.iter().copied().peekable();
        for stmt in &f.stmts {
            while let Some(&c) = comments.peek()
                && c.start < stmt.span.start
            {
                items.push(Item::Comment(c));
                comments.next();
            }
            let mut verbatim = false;
            while let Some(&c) = comments.peek()
                && c.start < stmt.span.end
            {
                verbatim = true;
                comments.next();
            }
            let trailing = comments
                .peek()
                .copied()
                .filter(|c| !self.src[stmt.span.end as usize..c.start as usize].contains('\n'));
            if trailing.is_some() {
                comments.next();
            }
            items.push(Item::Stmt {
                stmt,
                trailing,
                verbatim,
            });
        }
        items.extend(comments.map(Item::Comment));

        // Blank line before each item? (Never before the first.)
        let blank: Vec<bool> = items
            .iter()
            .enumerate()
            .map(|(i, it)| {
                i > 0 && {
                    let gap = &self.src[items[i - 1].end() as usize..it.start() as usize];
                    gap.matches('\n').count() >= 2
                }
            })
            .collect();

        let mut out = String::new();
        let mut i = 0;
        while i < items.len() {
            if blank[i] {
                out.push('\n');
            }
            match &items[i] {
                Item::Comment(c) => {
                    out.push_str(self.text(*c).trim_end());
                    out.push('\n');
                    i += 1;
                }
                Item::Stmt { .. } => {
                    // A block: consecutive statements with no blank line between.
                    let mut j = i + 1;
                    while j < items.len() && !blank[j] && matches!(items[j], Item::Stmt { .. }) {
                        j += 1;
                    }
                    self.block(&items[i..j], &mut out);
                    i = j;
                }
            }
        }
        out
    }

    fn block(&self, items: &[Item], out: &mut String) {
        let heads: Vec<String> = items
            .iter()
            .map(|it| match it {
                Item::Stmt { stmt, .. } => self.head(stmt),
                Item::Comment(_) => String::new(),
            })
            .collect();
        let width = items
            .iter()
            .zip(&heads)
            .filter(|(it, _)| {
                matches!(
                    it,
                    Item::Stmt {
                        verbatim: false,
                        ..
                    }
                )
            })
            .map(|(_, h)| h.chars().count())
            .max()
            .unwrap_or(0);
        let mut lines: Vec<(String, Option<Span>)> = Vec::new();
        for (it, head) in items.iter().zip(&heads) {
            let Item::Stmt {
                stmt,
                trailing,
                verbatim,
            } = it
            else {
                continue;
            };
            let line = if *verbatim {
                self.text(stmt.span).to_string()
            } else {
                let pad = width - head.chars().count();
                let prefix = format!("{head}{} = ", " ".repeat(pad));
                let mut s = self.value(stmt, &prefix);
                if let Some((lo, hi)) = &stmt.range {
                    s.push_str(&format!(" in {}..{}", self.expr(lo), self.expr(hi)));
                }
                s
            };
            lines.push((line, *trailing));
        }
        // Trailing comments line up (gofmt style) across single-line statements.
        let comment_col = lines
            .iter()
            .filter(|(l, c)| c.is_some() && !l.contains('\n'))
            .map(|(l, _)| l.chars().count())
            .max()
            .unwrap_or(0);
        for (mut line, trailing) in lines {
            if let Some(c) = trailing {
                let pad = if line.contains('\n') {
                    1
                } else {
                    comment_col - line.chars().count() + 1
                };
                line.push_str(&" ".repeat(pad));
                line.push_str(self.text(c).trim_end());
            }
            out.push_str(&line);
            out.push('\n');
        }
    }

    /// `let name`, `param k: int`, …
    fn head(&self, s: &Stmt) -> String {
        let mut h = format!("{} {}", s.kind.keyword(), s.name.name);
        if let Some(t) = &s.ty {
            h.push_str(": ");
            h.push_str(&t.name);
        }
        h
    }

    /// `prefix` + the value, breaking a top-level `|>` chain if it is too long.
    fn value(&self, s: &Stmt, prefix: &str) -> String {
        let flat = format!("{prefix}{}", self.expr(&s.value));
        let range_len = s
            .range
            .as_ref()
            .map_or(0, |(lo, hi)| 5 + self.expr(lo).len() + self.expr(hi).len());
        if flat.chars().count() + range_len <= MAX_WIDTH {
            return flat;
        }
        // Collect the chain: receiver |> f1(..) |> f2(..)
        let mut links = Vec::new();
        let mut e = &s.value;
        while let ExprKind::Call {
            func,
            args,
            style: CallStyle::Pipe { parens },
        } = &e.kind
        {
            links.push(if *parens {
                format!("|> {}({})", func.name, self.args(&args[1..]))
            } else {
                format!("|> {}", func.name)
            });
            e = &args[0].value;
        }
        if links.is_empty() {
            return flat;
        }
        let mut out = format!("{prefix}{}", self.expr(e));
        for l in links.iter().rev() {
            out.push('\n');
            out.push_str(INDENT);
            out.push_str(l);
        }
        out
    }

    fn args(&self, args: &[crate::ast::Arg]) -> String {
        args.iter()
            .map(|a| match &a.name {
                Some(n) => format!("{}={}", n.name, self.expr(&a.value)),
                None => self.expr(&a.value),
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn expr(&self, e: &Expr) -> String {
        match &e.kind {
            ExprKind::Number { .. } | ExprKind::Color(_) | ExprKind::Error => {
                self.text(e.span).to_string()
            }
            ExprKind::Name(id) => id.name.clone(),
            ExprKind::Call { func, args, style } => match style {
                CallStyle::Plain => format!("{}({})", func.name, self.args(args)),
                CallStyle::Pipe { parens } => {
                    let recv = self.expr(&args[0].value);
                    if *parens {
                        format!("{recv} |> {}({})", func.name, self.args(&args[1..]))
                    } else {
                        format!("{recv} |> {}", func.name)
                    }
                }
                CallStyle::Method { parens } => {
                    let recv = self.expr(&args[0].value);
                    if *parens {
                        format!("{recv}.{}({})", func.name, self.args(&args[1..]))
                    } else {
                        format!("{recv}.{}", func.name)
                    }
                }
            },
            ExprKind::Neg(x) => format!("-{}", self.expr(x)),
            ExprKind::Binary { op, lhs, rhs } => {
                format!("{} {} {}", self.expr(lhs), op.symbol(), self.expr(rhs))
            }
            ExprKind::Swizzle { base, comps } => format!("{}.{}", self.expr(base), comps.name),
            ExprKind::Stops(stops) => format!(
                "[{}]",
                stops
                    .iter()
                    .map(|(t, v)| format!("{}: {}", self.expr(t), self.expr(v)))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            ExprKind::Paren(x) => format!("({})", self.expr(x)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt(s: &str) -> String {
        format(s).unwrap()
    }

    #[test]
    fn canonical_spacing_and_alignment() {
        let src = "param rows:int=8\nparam gap=0.03 in 0.0 .. 0.1\nlet  b=bricks(uv,rows = rows,gap=gap)*2\n\n\n\nout height=b|>invert\n";
        assert_eq!(
            fmt(src),
            "param rows: int = 8\nparam gap       = 0.03 in 0.0..0.1\nlet b           = bricks(uv, rows=rows, gap=gap) * 2\n\nout height = b |> invert\n"
        );
    }

    #[test]
    fn comments_are_preserved() {
        let src = "// header\n\nlet a = 1 // one\n// about b\nlet bb = 2\nlet c = f(1, // inside\n  2)\n// tail\n";
        let out = fmt(src);
        assert_eq!(
            out,
            "// header\n\nlet a = 1 // one\n// about b\nlet bb = 2\nlet c = f(1, // inside\n  2)\n// tail\n"
        );
        // Trailing comments line up within a block.
        assert_eq!(
            fmt("let a = 1 // x\nlet long = 22 // y\n"),
            "let a    = 1  // x\nlet long = 22 // y\n"
        );
    }

    #[test]
    fn long_pipes_break() {
        let src = "let height = cells |> smoothstep(0.0, 0.6) |> invert |> remap(0.0, 1.0, 0.2, 0.9) |> posterize(8)\n";
        let out = fmt(src);
        assert_eq!(
            out,
            "let height = cells\n    |> smoothstep(0.0, 0.6)\n    |> invert\n    |> remap(0.0, 1.0, 0.2, 0.9)\n    |> posterize(8)\n"
        );
        assert_eq!(fmt(&out), out, "broken chains are stable");
    }

    #[test]
    fn keeps_structure() {
        let src = "let a = -(uv.x + 1.0) * (2 - uv.y) % 3\nlet b = uv.x.sin()\nlet c = gradient_map(a, [0.0:#000, 1:#fff]).rgb\n";
        assert_eq!(
            fmt(src),
            "let a = -(uv.x + 1.0) * (2 - uv.y) % 3\nlet b = uv.x.sin()\nlet c = gradient_map(a, [0.0: #000, 1: #fff]).rgb\n"
        );
    }

    #[test]
    fn idempotent_and_semantics_preserving_on_examples() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
        let opts = crate::Options {
            width: 32,
            height: 32,
            ..Default::default()
        };
        for e in std::fs::read_dir(dir).unwrap() {
            let path = e.unwrap().path();
            let src = std::fs::read_to_string(&path).unwrap();
            let once = fmt(&src);
            assert_eq!(fmt(&once), once, "not idempotent: {}", path.display());
            let a = crate::compile(&src, &opts).program.unwrap().to_string();
            let b = crate::compile(&once, &opts).program.unwrap().to_string();
            assert_eq!(a, b, "formatting changed the program: {}", path.display());
        }
    }

    #[test]
    fn refuses_parse_errors() {
        assert!(format("let = 3").is_err());
    }
}
