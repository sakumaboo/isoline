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
//! - runs of blank lines collapse to one; the file ends with one newline;
//! - each `#[...]` attribute group goes on its own line directly above its
//!   statement, as `#[name(arg, arg), name]` (empty parens are dropped); stacked
//!   groups stay separate lines. Attributes belong to their statement, so they do
//!   not end an `=`-alignment block, and a comment anywhere between the first `#[`
//!   and the end of the statement keeps the whole thing (attributes included)
//!   verbatim, like any other comment inside a statement.
//!
//! - `block` items (§5.6, "Blocks and attributes"): the header on one line,
//!   `block name(a: T = x, b = y) -> out: T {`, or past [`MAX_WIDTH`] one input
//!   per line (indented 4, trailing comma) with `) -> outputs {` on its own line,
//!   the parenthesised output list breaking the same way if still too long. The
//!   body is indented 4 and laid out like the top level (runs, `=` alignment,
//!   trailing comments, broken chains); the tail is on its own line, a named tail
//!   on one line or one `name: expr` per line; `}` is alone at column 0. A block
//!   is set off from neighbouring statements by one blank line (a comment directly
//!   above it stays attached), and no blank line follows `{` or precedes `}`.
//!   Comments inside a block keep only the piece they sit in verbatim: the
//!   attribute lines, the header (`block` to `{`), one body `let`, or the tail. A
//!   comment right after `{` trails the header line.
//!
//! - `fn` items (§5.8.7): a one-expression `fn` is one line,
//!   `fn name(p: T, q: U = d) -> R = expr`, never part of an `=`-alignment run;
//!   past [`MAX_WIDTH`] its parameters break one per line and `) -> R = expr`
//!   follows. A block-body `fn` is laid out like a `block` item. A comment
//!   inside a one-expression `fn` keeps it verbatim.
//!
//! Literals (numbers, colours, attribute strings) are copied from the source, never re-printed, so
//! formatting cannot change a value. The output is idempotent (tested).

use crate::ast::{
    AttrArg, Block, CallStyle, Expr, ExprKind, File, FnDef, Stmt, StmtKind, Tail, TailKind,
};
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
        /// A comment inside a non-block statement: print it as written.
        verbatim: bool,
        /// For a `block` item: the comments between its first `#[` and its `}`,
        /// which [`Printer::block_item`] places itself.
        inner: Vec<Span>,
    },
    /// A block body's output expression.
    Tail {
        tail: &'a Tail,
        trailing: Option<Span>,
        verbatim: bool,
    },
    Comment(Span),
}

impl Item<'_> {
    fn start(&self) -> u32 {
        match self {
            Item::Stmt { stmt, .. } => stmt.full_span().start,
            Item::Tail { tail, .. } => tail.span.start,
            Item::Comment(c) => c.start,
        }
    }
    fn end(&self) -> u32 {
        match self {
            Item::Stmt { stmt, trailing, .. } => trailing.map_or(stmt.span.end, |c| c.end),
            Item::Tail { tail, trailing, .. } => trailing.map_or(tail.span.end, |c| c.end),
            Item::Comment(c) => c.end,
        }
    }
    /// A `block` item or a block-body `fn`: laid out with braces, and set off
    /// by blank lines.
    fn is_block(&self) -> bool {
        matches!(self, Item::Stmt { stmt, .. } if braced(stmt))
    }
    /// A statement or tail that can share an `=`-alignment run (not a `fn`).
    fn in_run(&self) -> bool {
        match self {
            Item::Stmt { stmt, .. } => !self.is_block() && stmt.kind != StmtKind::Fn,
            Item::Tail { .. } => true,
            Item::Comment(_) => false,
        }
    }
}

/// A `block`, or a `fn` with a `{ }` body.
fn braced(s: &Stmt) -> bool {
    s.kind == StmtKind::Block || s.func.as_ref().is_some_and(|f| f.body.is_some())
}

struct Printer<'s> {
    src: &'s str,
}

impl Printer<'_> {
    fn text(&self, s: Span) -> &str {
        &self.src[s.range()]
    }

    fn file(&self, f: &File) -> String {
        let items = self.items(&f.stmts, None, &f.comments);
        let mut out = String::new();
        self.items_out(&items, "", &mut out);
        out
    }

    /// Interleave `stmts` (then `tail`) and `comments` in source order, deciding
    /// which comments trail a statement and which statements must stay verbatim.
    fn items<'a>(
        &self,
        stmts: &'a [Stmt],
        tail: Option<&'a Tail>,
        comments: &[Span],
    ) -> Vec<Item<'a>> {
        let mut items: Vec<Item> = Vec::new();
        let mut comments = comments.iter().copied().peekable();
        for stmt in stmts {
            while let Some(&c) = comments.peek()
                && c.start < stmt.full_span().start
            {
                items.push(Item::Comment(c));
                comments.next();
            }
            let mut verbatim = false;
            let mut inner = Vec::new();
            while let Some(&c) = comments.peek()
                && c.start < stmt.span.end
            {
                if braced(stmt) {
                    inner.push(c);
                } else {
                    verbatim = true;
                }
                comments.next();
            }
            let trailing = self.trailing(&mut comments, stmt.span.end);
            items.push(Item::Stmt {
                stmt,
                trailing,
                verbatim,
                inner,
            });
        }
        if let Some(tail) = tail {
            while let Some(&c) = comments.peek()
                && c.start < tail.span.start
            {
                items.push(Item::Comment(c));
                comments.next();
            }
            let mut verbatim = false;
            while let Some(&c) = comments.peek()
                && c.start < tail.span.end
            {
                verbatim = true;
                comments.next();
            }
            let trailing = self.trailing(&mut comments, tail.span.end);
            items.push(Item::Tail {
                tail,
                trailing,
                verbatim,
            });
        }
        items.extend(comments.map(Item::Comment));
        items
    }

    /// The next comment, if it starts on the line where a piece ends at `end`.
    fn trailing(
        &self,
        comments: &mut std::iter::Peekable<impl Iterator<Item = Span>>,
        end: u32,
    ) -> Option<Span> {
        let c = comments
            .peek()
            .copied()
            .filter(|c| !self.src[end as usize..c.start as usize].contains('\n'))?;
        comments.next();
        Some(c)
    }

    /// Print `items`, each line prefixed by `indent`.
    fn items_out(&self, items: &[Item], indent: &str, out: &mut String) {
        // Blank line before each item? (Never before the first.) Runs of blank
        // lines collapse to one; a block is set off from the statements around
        // it by exactly one (a comment directly above a block stays attached).
        let blank: Vec<bool> = items
            .iter()
            .enumerate()
            .map(|(i, it)| {
                i > 0 && {
                    let prev = &items[i - 1];
                    let gap = &self.src[prev.end() as usize..it.start() as usize];
                    gap.matches('\n').count() >= 2
                        || prev.is_block()
                        || it.is_block() && !matches!(prev, Item::Comment(_))
                }
            })
            .collect();

        let mut i = 0;
        while i < items.len() {
            if blank[i] {
                out.push('\n');
            }
            match &items[i] {
                Item::Comment(c) => {
                    out.push_str(indent);
                    out.push_str(self.text(*c).trim_end());
                    out.push('\n');
                    i += 1;
                }
                Item::Stmt {
                    stmt,
                    trailing,
                    inner,
                    ..
                } if braced(stmt) => {
                    out.push_str(&self.block_item(stmt, inner));
                    if let Some(c) = trailing {
                        out.push(' ');
                        out.push_str(self.text(*c).trim_end());
                    }
                    out.push('\n');
                    i += 1;
                }
                Item::Stmt {
                    stmt,
                    trailing,
                    verbatim,
                    ..
                } if stmt.kind == StmtKind::Fn => {
                    let mut line = if *verbatim {
                        format!("{indent}{}", self.text(stmt.full_span()))
                    } else {
                        let mut s = String::new();
                        for &group in &stmt.attr_groups {
                            s.push_str(&format!(
                                "{indent}{}
",
                                self.attr_group(stmt, group)
                            ));
                        }
                        s + &self.fn_expr(stmt)
                    };
                    if let Some(c) = trailing {
                        line.push(' ');
                        line.push_str(self.text(*c).trim_end());
                    }
                    out.push_str(&line);
                    out.push('\n');
                    i += 1;
                }
                _ => {
                    // A run: consecutive statements with no blank line between.
                    let mut j = i + 1;
                    while j < items.len() && !blank[j] && items[j].in_run() {
                        j += 1;
                    }
                    self.run(&items[i..j], indent, out);
                    i = j;
                }
            }
        }
    }

    fn run(&self, items: &[Item], indent: &str, out: &mut String) {
        let heads: Vec<String> = items
            .iter()
            .map(|it| match it {
                Item::Stmt { stmt, .. } => self.head(stmt),
                _ => String::new(),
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
            match it {
                Item::Stmt {
                    stmt,
                    trailing,
                    verbatim,
                    ..
                } => {
                    if *verbatim {
                        lines.push((
                            format!("{indent}{}", self.text(stmt.full_span())),
                            *trailing,
                        ));
                        continue;
                    }
                    // Attribute lines sit inside the alignment run: they belong
                    // to the statement below them, so they neither end the run
                    // nor count towards its `=` column.
                    for &group in &stmt.attr_groups {
                        lines.push((format!("{indent}{}", self.attr_group(stmt, group)), None));
                    }
                    let pad = width - head.chars().count();
                    let prefix = format!("{indent}{head}{} = ", " ".repeat(pad));
                    let mut line = self.value(stmt, &prefix, indent);
                    if let Some((lo, hi)) = &stmt.range {
                        line.push_str(&format!(" in {}..{}", self.expr(lo), self.expr(hi)));
                    }
                    self.pass_settings(stmt, indent, &mut line);
                    lines.push((line, *trailing));
                }
                Item::Tail {
                    tail,
                    trailing,
                    verbatim,
                } => {
                    let line = if *verbatim {
                        format!("{indent}{}", self.text(tail.span))
                    } else {
                        self.tail(tail, indent)
                    };
                    lines.push((line, *trailing));
                }
                Item::Comment(_) => {}
            }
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

    /// A `block` item, attribute lines to `}` (no final newline). `inner` are
    /// the comments from its first `#[` to its `}`: a comment among the
    /// attributes keeps them verbatim, one inside the header keeps the header
    /// verbatim, and one right after `{` trails the header line; the body's
    /// comments are placed like top-level ones.
    fn block_item(&self, stmt: &Stmt, inner: &[Span]) -> String {
        let (header, body, lets, tail) = match (&stmt.block, &stmt.func) {
            (Some(b), _) => (self.header(&stmt.name.name, b), b.body, &b.lets, &b.tail),
            (None, Some(f)) => (
                self.fn_header(&stmt.name.name, f, " {"),
                f.body.expect("a braced fn has a body"),
                &f.lets,
                &f.tail,
            ),
            _ => unreachable!("a braced item is a block or a fn"),
        };
        let open_end = body.start + 1; // just past `{`
        let in_attrs = inner.iter().any(|c| c.start < stmt.span.start);
        let in_header = inner
            .iter()
            .any(|c| stmt.span.start <= c.start && c.start < body.start);
        let mut body_comments: Vec<Span> = inner
            .iter()
            .copied()
            .filter(|c| c.start > body.start)
            .collect();

        let mut s = String::new();
        if let Some(attrs) = stmt.attrs_span() {
            if in_attrs {
                let text = &self.src[attrs.start as usize..stmt.span.start as usize];
                s.push_str(text.trim_end());
                s.push('\n');
            } else {
                for &group in &stmt.attr_groups {
                    s.push_str(&self.attr_group(stmt, group));
                    s.push('\n');
                }
            }
        }
        if in_header {
            s.push_str(&self.src[stmt.span.start as usize..open_end as usize]);
        } else {
            s.push_str(&header);
        }
        let first = lets.first().map_or(tail.span, |l| l.span);
        if let Some(&c) = body_comments.first()
            && c.start < first.start
            && !self.src[open_end as usize..c.start as usize].contains('\n')
        {
            s.push(' ');
            s.push_str(self.text(c).trim_end());
            body_comments.remove(0);
        }
        s.push('\n');
        let items = self.items(lets, Some(tail), &body_comments);
        self.items_out(&items, INDENT, &mut s);
        s.push('}');
        s
    }

    /// `block name(inputs) -> outputs {`, broken one input (then one output)
    /// per line past [`MAX_WIDTH`].
    fn header(&self, name: &str, b: &Block) -> String {
        let inputs: Vec<String> = b
            .inputs
            .iter()
            .map(|i| {
                let mut s = i.name.name.clone();
                if let Some(t) = &i.ty {
                    s.push_str(": ");
                    s.push_str(&t.name);
                }
                if let Some(v) = &i.binding {
                    s.push_str(" = ");
                    s.push_str(&self.expr(v));
                }
                s
            })
            .collect();
        let outputs: Vec<String> = b
            .outputs
            .iter()
            .map(|o| match &o.ty {
                Some(t) => format!("{}: {}", o.name.name, t.name),
                None => o.name.name.clone(),
            })
            .collect();
        let outs = if b.outputs_parens {
            format!("({})", outputs.join(", "))
        } else {
            outputs.join(", ")
        };
        let flat = format!("block {name}({}) -> {outs} {{", inputs.join(", "));
        if flat.chars().count() <= MAX_WIDTH {
            return flat;
        }
        let mut s = format!("block {name}(");
        if !inputs.is_empty() {
            s.push('\n');
            for i in &inputs {
                s.push_str(&format!("{INDENT}{i},\n"));
            }
        }
        let close = format!(") -> {outs} {{");
        let last_line = s.rsplit('\n').next().unwrap_or("").chars().count();
        if !b.outputs_parens || last_line + close.chars().count() <= MAX_WIDTH {
            s.push_str(&close);
            return s;
        }
        s.push_str(") -> (\n");
        for o in &outputs {
            s.push_str(&format!("{INDENT}{o},\n"));
        }
        s.push_str(") {");
        s
    }

    /// A `fn`'s parameters, `name: type = default`.
    fn fn_params(&self, f: &FnDef) -> Vec<String> {
        f.params
            .iter()
            .map(|p| {
                let mut s = p.name.name.clone();
                if let Some(t) = &p.ty {
                    s.push_str(": ");
                    s.push_str(&t.name);
                }
                if let Some(d) = &p.default {
                    s.push_str(" = ");
                    s.push_str(&self.expr(d));
                }
                s
            })
            .collect()
    }

    /// `fn name(params) -> T` + `end`, one parameter per line past
    /// [`MAX_WIDTH`].
    fn fn_header(&self, name: &str, f: &FnDef, end: &str) -> String {
        let params = self.fn_params(f);
        let flat = format!("fn {name}({}) -> {}{end}", params.join(", "), f.ret.name);
        if flat.chars().count() <= MAX_WIDTH || params.is_empty() {
            return flat;
        }
        let mut s = format!("fn {name}(\n");
        for p in &params {
            s.push_str(&format!("{INDENT}{p},\n"));
        }
        s + &format!(") -> {}{end}", f.ret.name)
    }

    /// A one-expression `fn` (no attributes, no final newline): on one line
    /// when it fits, else its parameters one per line, then `) -> T = expr`
    /// with a long `|>` chain broken.
    fn fn_expr(&self, stmt: &Stmt) -> String {
        let f = stmt.func.as_deref().expect("a fn item has a definition");
        let TailKind::Expr(e) = &f.tail.kind else {
            return self.text(stmt.span).to_string();
        };
        let name = &stmt.name.name;
        let params = self.fn_params(f);
        let flat = format!(
            "fn {name}({}) -> {} = {}",
            params.join(", "),
            f.ret.name,
            self.expr(e)
        );
        if flat.chars().count() <= MAX_WIDTH {
            return flat;
        }
        if params.is_empty() {
            return self.chain(&format!("fn {name}() -> {} = ", f.ret.name), e, 0, "");
        }
        let mut s = format!("fn {name}(\n");
        for p in &params {
            s.push_str(&format!("{INDENT}{p},\n"));
        }
        s + &self.chain(&format!(") -> {} = ", f.ret.name), e, 0, "")
    }

    /// The body's output expression: a plain one (its `|>` chain broken past
    /// [`MAX_WIDTH`]) or a named tail, one `name: expr` per line if too long.
    fn tail(&self, t: &Tail, indent: &str) -> String {
        match &t.kind {
            TailKind::Expr(e) => self.chain(indent, e, 0, indent),
            TailKind::Named(entries) => {
                let entries: Vec<String> = entries
                    .iter()
                    .map(|e| format!("{}: {}", e.name.name, self.expr(&e.value)))
                    .collect();
                let flat = format!("{indent}({})", entries.join(", "));
                if flat.chars().count() <= MAX_WIDTH {
                    return flat;
                }
                let mut s = format!("{indent}(\n");
                for e in &entries {
                    s.push_str(&format!("{indent}{INDENT}{e},\n"));
                }
                s.push_str(indent);
                s.push(')');
                s
            }
            TailKind::Error => self.text(t.span).to_string(),
        }
    }

    /// `#[a(1, 2), b]`: the attributes of `stmt` that lie inside `group`.
    fn attr_group(&self, stmt: &Stmt, group: Span) -> String {
        let attrs: Vec<String> = stmt
            .attrs
            .iter()
            .filter(|a| group.start <= a.span.start && a.span.end <= group.end)
            .map(|a| {
                if a.args.is_empty() {
                    return a.name.name.clone();
                }
                let args: Vec<String> = a
                    .args
                    .iter()
                    .map(|arg| match arg {
                        AttrArg::Expr(e) => self.expr(e),
                        AttrArg::Str(_, span) => self.text(*span).to_string(),
                    })
                    .collect();
                format!("{}({})", a.name.name, args.join(", "))
            })
            .collect();
        format!("#[{}]", attrs.join(", "))
    }

    /// A `pass` item's settings after its value: ` with res=512, addr=clamp`
    /// on the same line, or on the next one (indented 4) past [`MAX_WIDTH`].
    fn pass_settings(&self, s: &Stmt, indent: &str, line: &mut String) {
        let Some(p) = s.pass.as_deref().filter(|p| p.with.is_some()) else {
            return;
        };
        let settings: Vec<String> = p
            .settings
            .iter()
            .map(|st| format!("{}={}", st.name.name, self.expr(&st.value)))
            .collect();
        let with = format!("with {}", settings.join(", "));
        let last = line.rsplit('\n').next().unwrap_or("");
        if last.chars().count() + 1 + with.chars().count() > MAX_WIDTH {
            line.push('\n');
            line.push_str(indent);
            line.push_str(INDENT);
        } else {
            line.push(' ');
        }
        line.push_str(&with);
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
    fn value(&self, s: &Stmt, prefix: &str, indent: &str) -> String {
        let range_len = s
            .range
            .as_ref()
            .map_or(0, |(lo, hi)| 5 + self.expr(lo).len() + self.expr(hi).len());
        self.chain(prefix, &s.value, range_len, indent)
    }

    /// `prefix` + `e`; if that (plus `extra` columns after it) passes
    /// [`MAX_WIDTH`] and `e` is a `|>` chain, one call per line, indented 4
    /// past `indent`.
    fn chain(&self, prefix: &str, e: &Expr, extra: usize, indent: &str) -> String {
        let flat = format!("{prefix}{}", self.expr(e));
        if flat.chars().count() + extra <= MAX_WIDTH {
            return flat;
        }
        // Collect the chain: receiver |> f1(..) |> f2(..)
        let mut links = Vec::new();
        let mut e = e;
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
            out.push_str(indent);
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
            ExprKind::Number { .. } | ExprKind::Color(_) | ExprKind::Str(_) | ExprKind::Error => {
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
    fn attributes_canonical_form() {
        let src = "#[ pos( 320 ,-120 , ) ,preview,collapsed() ]\n  #[color(#FFB000),doc( \"a \\\"b\\\"\" )]\nlet a=1\n";
        let out = fmt(src);
        assert_eq!(
            out,
            "#[pos(320, -120), preview, collapsed]\n#[color(#FFB000), doc(\"a \\\"b\\\"\")]\nlet a = 1\n"
        );
        assert_eq!(fmt(&out), out);
        // Same-line attributes move above their statement.
        assert_eq!(fmt("#[pos(0,0)] out o = 1"), "#[pos(0, 0)]\nout o = 1\n");
    }

    #[test]
    fn attributes_do_not_break_alignment() {
        let src = "let a = 1\n#[pos(0, 0)]\nlet long = 2\n#[x]\n\n#[y]\nlet c = 3\n";
        assert_eq!(
            fmt(src),
            "let a    = 1\n#[pos(0, 0)]\nlet long = 2\n#[x]\n#[y]\nlet c    = 3\n"
        );
        // A blank line before the attributes still ends the block.
        assert_eq!(
            fmt("let a = 1\n\n#[x]\nlet long = 2\n"),
            "let a = 1\n\n#[x]\nlet long = 2\n"
        );
    }

    #[test]
    fn comments_around_attributes() {
        // Own-line comments above the attributes stay above; trailing comments on
        // the statement stay put.
        let src = "// about a\n#[pos(1,2)]\nlet a=1 // one\nlet bb=2\n";
        assert_eq!(
            fmt(src),
            "// about a\n#[pos(1, 2)]\nlet a  = 1 // one\nlet bb = 2\n"
        );
        // A comment between the attributes and the statement (or inside a group)
        // keeps the whole statement verbatim.
        for src in [
            "#[pos(1,2)] // node\nlet a=1\nlet bb = 2\n",
            "#[pos(1,2)]\n// node\n#[x]\nlet a=1\nlet bb = 2\n",
            "#[pos(1, // x\n 2)]\nlet a=1\nlet bb = 2\n",
        ] {
            let out = fmt(src);
            let verbatim = src.split_once("\nlet bb").unwrap().0;
            assert_eq!(out, format!("{verbatim}\nlet bb = 2\n"), "{src}");
            assert_eq!(fmt(&out), out);
        }
    }

    #[test]
    fn attributes_do_not_change_the_program() {
        let opts = crate::Options {
            width: 16,
            height: 16,
            ..Default::default()
        };
        let plain =
            "param f = 4 in 1..8\nlet n = perlin(uv, freq=f)\nout height = n\nset seed = 2\n";
        let tagged = "#[pos(0, 0)]\nparam f = 4 in 1..8\n#[pos(-40, 8), preview]\n#[color(#ffb000), doc(\"noise\")]\nlet n = perlin(uv, freq=f)\n#[collapsed]\nout height = n\n#[x(1 + 2 * uv.x)] set seed = 2\n";
        let a = crate::compile(plain, &opts);
        let b = crate::compile(tagged, &opts);
        // Only the unknown attribute `x` is reported, as a warning.
        let codes: Vec<&str> = b.diagnostics.iter().map(|d| d.code).collect();
        assert_eq!(codes, ["W0005"], "{:?}", b.diagnostics);
        assert_eq!(
            a.program.unwrap().to_string(),
            b.program.unwrap().to_string()
        );
        let once = fmt(tagged);
        assert_eq!(fmt(&once), once);
    }

    /// `src` formats to `want`, which is stable, and both compile to the same IR.
    fn assert_fmt(src: &str, want: &str) {
        let out = fmt(src);
        assert_eq!(out, want, "\n--- got ---\n{out}--- want ---\n{want}");
        assert_eq!(fmt(&out), out, "not idempotent:\n{out}");
        assert_same_program(src, &out);
    }

    fn assert_same_program(a: &str, b: &str) {
        let opts = crate::Options {
            width: 16,
            height: 16,
            ..Default::default()
        };
        let a = crate::compile(a, &opts);
        let b = crate::compile(b, &opts);
        assert!(!a.has_errors(), "{:?}", a.diagnostics);
        assert_eq!(
            a.program.unwrap().to_string(),
            b.program.unwrap().to_string()
        );
    }

    #[test]
    fn block_canonical_layout() {
        let src = "param rows: int=8\nlet aa=1\n#[ pos( 40,80 ) ]\nblock   shape(rows: int=rows,\n   gap = 0.03 ,) -> ( s:sdf ) {\n\n  let b=bricks(uv, rows=rows, gap=gap)\n\n\n  let chip=fbm(uv,freq=16)*0.04\n      let c = b+chip\n    (s: c|>round(0.01))\n\n}\nout o=shape\n";
        assert_fmt(
            src,
            "param rows: int = 8\nlet aa{0}= 1\n\n#[pos(40, 80)]\nblock shape(rows: int = rows, gap = 0.03) -> (s: sdf) {\n    let b = bricks(uv, rows=rows, gap=gap)\n\n    let chip = fbm(uv, freq=16) * 0.04\n    let c    = b + chip\n    (s: c |> round(0.01))\n}\n\nout o = shape\n"
                .replace("{0}", &" ".repeat(10))
                .as_str(),
        );
        // Plain outputs stay plain; inputs without a type or binding print alone.
        assert_fmt(
            "block m(d=1)->m{d}\nout o=m\n",
            "block m(d = 1) -> m {\n    d\n}\n\nout o = m\n",
        );
    }

    #[test]
    fn long_block_headers_wrap() {
        let src = "param scale: int = 6\nblock terrain(freq: int = scale, sea: float = 0.45, sharp: float = 0.02) -> (height: float, coast: float) {\n    let h = ridged(uv, freq=freq, octaves=5)\n    (height: h, coast: h |> smoothstep(sea - sharp, sea + sharp))\n}\nout o = terrain.coast\n";
        let want = "param scale: int = 6\n\nblock terrain(\n    freq: int = scale,\n    sea: float = 0.45,\n    sharp: float = 0.02,\n) -> (height: float, coast: float) {\n    let h = ridged(uv, freq=freq, octaves=5)\n    (height: h, coast: h |> smoothstep(sea - sharp, sea + sharp))\n}\n\nout o = terrain.coast\n";
        assert_fmt(src, want);
        // The wrapped form is what fmt reads back; a header that fits is joined.
        assert_fmt(
            "block n(\n    f: int = 4,\n) -> v {\n    fbm(uv, freq=f)\n}\nout o = n\n",
            "block n(f: int = 4) -> v {\n    fbm(uv, freq=f)\n}\n\nout o = n\n",
        );
        // Still too long after the inputs break: the output list breaks too.
        let outs = "(first_output: float, second_output: float, third_output: float, fourth_output: float)";
        let src = format!(
            "block t(a = 1.0, b = 2.0, c = 3.0, d = 4.0, e = 5.0, f = 6.0, g = 7.0) -> {outs} {{\n    (first_output: a, second_output: b, third_output: c, fourth_output: d)\n}}\nout o = t.first_output\n"
        );
        let want = "block t(\n    a = 1.0,\n    b = 2.0,\n    c = 3.0,\n    d = 4.0,\n    e = 5.0,\n    f = 6.0,\n    g = 7.0,\n) -> (\n    first_output: float,\n    second_output: float,\n    third_output: float,\n    fourth_output: float,\n) {\n    (first_output: a, second_output: b, third_output: c, fourth_output: d)\n}\n\nout o = t.first_output\n";
        assert_fmt(&src, want);
    }

    #[test]
    fn named_tails_and_chains_in_bodies() {
        // A named tail past 90 columns: one entry per line, trailing comma.
        let src = "param sea = 0.45\nblock terrain(freq: int = 6, s = sea) -> (height: float, coast: float, shore: float) {\n    let h = ridged(uv, freq=freq, octaves=5)\n    (height: h, coast: h |> smoothstep(s - 0.02, s + 0.02), shore: h |> smoothstep(s, s + 0.1))\n}\nout o = terrain.shore\n";
        let want = "param sea = 0.45\n\nblock terrain(freq: int = 6, s = sea) -> (height: float, coast: float, shore: float) {\n    let h = ridged(uv, freq=freq, octaves=5)\n    (\n        height: h,\n        coast: h |> smoothstep(s - 0.02, s + 0.02),\n        shore: h |> smoothstep(s, s + 0.1),\n    )\n}\n\nout o = terrain.shore\n";
        assert_fmt(src, want);
        // Body lets and plain tails break `|>` chains past 90 columns (counting
        // the indent), continuation lines 4 deeper.
        let chain = "smoothstep(0.0, 0.6) |> invert |> remap(0.0, 1.0, 0.2, 0.9) |> posterize(8)";
        let src = format!(
            "block m(d = 1.0) -> m {{\n    let a = fbm(uv, freq=3) |> {chain}\n    a |> {chain} |> invert\n}}\nout o = m\n"
        );
        let want = "block m(d = 1.0) -> m {\n    let a = fbm(uv, freq=3)\n        |> smoothstep(0.0, 0.6)\n        |> invert\n        |> remap(0.0, 1.0, 0.2, 0.9)\n        |> posterize(8)\n    a\n        |> smoothstep(0.0, 0.6)\n        |> invert\n        |> remap(0.0, 1.0, 0.2, 0.9)\n        |> posterize(8)\n        |> invert\n}\n\nout o = m\n";
        assert_fmt(&src, want);
    }

    #[test]
    fn comments_in_blocks() {
        // Own-line and trailing comments in a body are kept and aligned; a
        // comment after `{` trails the header, one after `}` trails the block.
        let src = "// shape node\nblock s(g = 0.03) -> d { // the shape\n  // bricks first\n  let b=bricks(uv, gap=g) // sdf\n  let chip=fbm(uv, freq=16)*0.04 // noise\n  // the output\n  b+chip\n  // end\n}   // done\nout o = s\n";
        let want = "// shape node\nblock s(g = 0.03) -> d { // the shape\n    // bricks first\n    let b    = bricks(uv, gap=g)       // sdf\n    let chip = fbm(uv, freq=16) * 0.04 // noise\n    // the output\n    b + chip\n    // end\n} // done\n\nout o = s\n";
        assert_fmt(src, want);
        // A comment inside one piece keeps only that piece verbatim.
        let src = "#[pos(1,2)] // node\nblock s(g=0.03,\n  // gap\n  k=2) -> d {\n  let b=f(1, // inside\n     2)\n  let cc=g*k\n  (d: b + // sum\n   cc)\n}\nout o=s\n";
        let want = "#[pos(1,2)] // node\nblock s(g=0.03,\n  // gap\n  k=2) -> d {\n    let b=f(1, // inside\n     2)\n    let cc = g * k\n    (d: b + // sum\n   cc)\n}\n\nout o = s\n";
        let out = fmt(src);
        assert_eq!(out, want, "\n{out}");
        assert_eq!(fmt(&out), out);
        // Formatting the rest of the block still happens around verbatim pieces.
        let src =
            "block s(g = 0.03) -> d { let b = f(1, // in\n 2)\n   let long_name=g\n b }\nout o=s\n";
        let out = fmt(src);
        assert_eq!(
            out,
            "block s(g = 0.03) -> d {\n    let b = f(1, // in\n 2)\n    let long_name = g\n    b\n}\n\nout o = s\n"
        );
        assert_eq!(fmt(&out), out);
    }

    #[test]
    fn blocks_are_set_off_by_blank_lines() {
        let src = "let a=1\nblock m(d=a)->m{d}\nblock n(d=m)->n{d}\n// about o\nout o=n\n";
        assert_fmt(
            src,
            "let a = 1\n\nblock m(d = a) -> m {\n    d\n}\n\nblock n(d = m) -> n {\n    d\n}\n\n// about o\nout o = n\n",
        );
        // A comment directly above a block (or its attributes) stays attached.
        assert_fmt(
            "let a = 1\n// node m\n#[pos(0, 0)]\nblock m(d = a) -> m {\n    d\n}\nout o = m\n",
            "let a = 1\n// node m\n#[pos(0, 0)]\nblock m(d = a) -> m {\n    d\n}\n\nout o = m\n",
        );
    }

    #[test]
    fn block_fixtures_are_stable_and_keep_their_program() {
        let bricks = "param rows: int = 8\nparam cols: int = 4\nparam gap       = 0.03 in 0.0..0.1\n\nset seed = 7\n\n#[pos(40, 80), doc(\"Chipped brick distance field\")]\nblock shape(rows: int = rows, cols: int = cols, gap: float = gap) -> s: sdf {\n    let b    = bricks(uv, rows=rows, cols=cols, offset=0.5, gap=gap)\n    let chip = fbm(uv, freq=16, octaves=4) * 0.04\n    (b + chip) |> round(0.01)\n}\n\n#[pos(320, 80), preview]\nblock mask(d: sdf = shape, soft: float = 0.004) -> m: float {\n    d |> fill(soft=soft)\n}\n\nlet height = mask * (0.85 + 0.15 * perlin(uv, freq=24))\n\nout height = height\nout orm    = pack(r=1.0 - 0.3 * (1.0 - mask), g=mix(0.9, 0.6, mask), b=0.0)\n";
        let terrain = "param scale: int = 6 in 1..32\n\n#[pos(40, 60), doc(\"Ridged heightfield with a coast mask\")]\nblock terrain(\n    freq: int = scale,\n    sea: float = 0.45,\n    sharp: float = 0.02,\n) -> (height: float, coast: float) {\n    let h = ridged(uv, freq=freq, octaves=5)\n    (height: h, coast: h |> smoothstep(sea - sharp, sea + sharp))\n}\n\nlet warp   = curl(uv, freq=3) * 0.02\nlet warped = terrain.height.at(uv + warp) // re-evaluates terrain at uv + warp\n\nout height = warped\nout coast  = terrain.coast\n";
        // Canonical text is left alone.
        for src in [bricks, terrain] {
            assert_fmt(src, src);
        }
        // Squashed and sprawled variants come back to it, with the same program.
        let squash = |s: &str| {
            s.lines()
                .map(|l| l.trim_start().replace(" = ", "=").replace(", ", ","))
                .collect::<Vec<_>>()
                .join("\n")
                + "\n"
        };
        for src in [bricks, terrain] {
            let messy = squash(src);
            let out = fmt(&messy);
            assert_eq!(out, src, "\n{messy}");
            assert_same_program(&messy, &out);
        }
    }

    #[test]
    fn refuses_parse_errors() {
        assert!(format("let = 3").is_err());
    }
}
