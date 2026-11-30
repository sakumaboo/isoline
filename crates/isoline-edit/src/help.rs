//! Help tooltips (#40, docs/guides/editor.md): what an item is and how to use
//! it, as plain text.
//!
//! One pure function per item kind, shared by every place that shows it:
//!
//! - [`builtin`]: a builtin's signature (parameter names, types and
//!   defaults; one line per overload), its doc string and its category;
//! - [`implicit`]: what `uv`, `texel`, `pi` and `tau` mean;
//! - [`user_fn`]: a `fn` of the file (#68): its signature and `#[doc]`;
//! - [`node`]: a node on the canvas: a block's header signature (inputs
//!   with types and bindings, outputs), a param's type, value and range, a
//!   `let` / `out`'s type and expression (and the builtin it calls), and the
//!   statement's `#[doc]` text;
//! - [`ident`]: the identifier at a byte offset of the source, for the code
//!   pane and the node editor: the same text as the node, builtin or
//!   implicit value it names;
//! - [`palette`]: a palette entry: a builtin's tip, or the entry's doc.

use isoline_lang::ast::{File, StmtKind};
use isoline_lang::builtins;
use isoline_lang::lexer::{Tok, lex};

use crate::graph::{Binding, Graph, Node};

/// What the implicit values mean.
const IMPLICIT: [(&str, &str); 4] = [
    (
        "uv",
        "uv: vec2 · implicit\nThe texture coordinate: 0..1 across the image, origin top-left, v down.\nThe graph is a function of uv; it tiles by default.",
    ),
    (
        "texel",
        "texel: vec2 · implicit\nThe size of one pixel in uv units (1 / resolution).\n`rand(uv / texel)` is per-pixel white noise.",
    ),
    ("pi", "pi: float · implicit\nπ = 3.14159…"),
    ("tau", "tau: float · implicit\nτ = 2π = 6.28318…"),
];

/// Signatures longer than this are written one parameter per line.
const LINE: usize = 64;

/// What implicit value `name` means.
pub fn implicit(name: &str) -> Option<String> {
    IMPLICIT
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, t)| t.to_string())
}

/// `sig` (`name(a: T, b: U = 1) -> R`) with one parameter per line when it
/// is long.
fn wrap_signature(sig: &str) -> String {
    if sig.chars().count() <= LINE {
        return sig.to_string();
    }
    let (Some(open), Some(close)) = (sig.find('('), sig.rfind(") -> ")) else {
        return sig.to_string();
    };
    let params = &sig[open + 1..close];
    if params.is_empty() {
        return sig.to_string();
    }
    let mut out = format!("{}(\n", &sig[..open]);
    for p in params.split(", ") {
        out += &format!("    {p},\n");
    }
    out += &sig[close..];
    out
}

/// A builtin's signature (one per overload), doc string and category.
pub fn builtin(name: &str) -> Option<String> {
    let all = builtins::lookup(name);
    let first = all.first()?;
    let mut out: Vec<String> = all.iter().map(|b| wrap_signature(&b.signature())).collect();
    let mut docs: Vec<&str> = Vec::new();
    for b in &all {
        if !b.doc.is_empty() && !docs.contains(&b.doc) {
            docs.push(b.doc);
        }
    }
    out.extend(docs.iter().map(|d| d.to_string()));
    out.push(format!("category: {}", first.category.name()));
    Some(out.join("\n"))
}

/// A `fn` of `file` (parsed from `src`): its signature (one parameter per
/// line when long), then its `#[doc]`.
pub fn user_fn(file: &File, src: &str, name: &str) -> Option<String> {
    let s = file
        .stmts
        .iter()
        .find(|s| s.kind == StmtKind::Fn && s.name.name == name)?;
    let f = s.func.as_deref()?;
    let mut out = wrap_signature(&f.signature(name, src));
    if let Some(d) = crate::graph::doc_attr(s) {
        out = format!("{out}\n{d}");
    }
    Some(out)
}

/// A palette entry's tip: the builtin's, or the entry's own doc (a `fn`'s
/// is its signature and `#[doc]`).
pub fn palette(item: &crate::palette::Item) -> String {
    match item.entry {
        // The `hex` entry inserts a literal, not the call (#98).
        crate::palette::Entry::Builtin(b) if b.name != "hex" => {
            builtin(b.name).unwrap_or_else(|| item.doc.clone())
        }
        _ => item.doc.clone(),
    }
}

/// `text` on one line, cut to `max` characters with `…`.
fn squash(text: &str, max: usize) -> String {
    let one = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= max {
        one
    } else {
        format!("{}…", one.chars().take(max - 1).collect::<String>())
    }
}

/// `: ty`, or nothing when the type is unknown.
fn typed(ty: Option<isoline_core::Type>) -> String {
    ty.map(|t| format!(": {t}")).unwrap_or_default()
}

/// What feeds input `k` of node `i`: its wire's source, or its binding.
fn binding(g: &Graph, i: usize, k: usize) -> Option<String> {
    match &g.nodes[i].inputs.get(k)?.binding {
        Binding::Wire => g
            .edges
            .iter()
            .find(|e| e.to == i && e.input == k)
            .map(|e| crate::graph::source_label(&g.nodes, e)),
        Binding::Expr(t) | Binding::Chip(t) => Some(squash(t, 40)),
        Binding::Default(t) => Some(format!("{} (default)", squash(t, 40))),
        Binding::Placeholder(_) | Binding::None => None,
    }
}

/// A block's header: `block name(a: T = binding, …) -> (o: T, …)`, one
/// input per line when long.
fn block_header(g: &Graph, i: usize) -> String {
    let n = &g.nodes[i];
    let inputs: Vec<String> = n
        .inputs
        .iter()
        .enumerate()
        .map(|(k, p)| {
            let b = binding(g, i, k).map_or(String::new(), |b| format!(" = {b}"));
            format!("{}{}{b}", p.name, typed(p.ty))
        })
        .collect();
    let outputs: Vec<String> = n
        .outputs
        .iter()
        .map(|p| format!("{}{}", p.name, typed(p.ty)))
        .collect();
    let outs = match outputs.as_slice() {
        [one] => one.clone(),
        many => format!("({})", many.join(", ")),
    };
    let one_line = format!("block {}({}) -> {outs}", n.name, inputs.join(", "));
    if one_line.chars().count() <= LINE || inputs.is_empty() {
        return one_line;
    }
    let mut out = format!("block {}(\n", n.name);
    for i in &inputs {
        out += &format!("    {i},\n");
    }
    out + &format!(") -> {outs}")
}

/// The tooltip of node `i` of `g`; `file` and `src` are the parse the graph
/// was built from. `None` for an error node, whose subtitle says it all.
pub fn node(g: &Graph, i: usize, file: &File, src: &str) -> Option<String> {
    let n = g.nodes.get(i)?;
    if n.broken.is_some() {
        return None;
    }
    let Some(kind) = n.kind else {
        return implicit(&n.name);
    };
    let mut parts: Vec<String> = Vec::new();
    if kind == StmtKind::Block {
        parts.push(block_header(g, i));
    } else {
        // The statement, when the graph still matches the text.
        let stmt = n
            .stmt
            .and_then(|s| file.stmts.get(s))
            .filter(|s| s.name.name == n.name && s.kind == kind);
        let value = stmt
            .and_then(|s| src.get(s.value.span.range()))
            .map(|v| squash(v, 60));
        let ty = match kind {
            StmtKind::Out => n.inputs.first().and_then(|p| p.ty),
            _ => n.outputs.first().and_then(|p| p.ty),
        };
        let kw = match kind {
            StmtKind::Param => "param",
            StmtKind::Out => "out",
            StmtKind::Pass => "pass",
            _ => "let",
        };
        let mut head = format!("{kw} {}{}", n.name, typed(ty));
        if let Some(v) = value {
            head += &format!(" = {v}");
        }
        if let Some(w) = stmt
            .and_then(|s| s.pass.as_deref())
            .and_then(|p| Some(p.with?.to(p.settings.last()?.span)))
            .and_then(|w| src.get(w.range()))
        {
            head += &format!(" {}", squash(w, 40));
        }
        if let Some((lo, hi)) = stmt.and_then(|s| s.range.as_ref())
            && let (Some(lo), Some(hi)) = (src.get(lo.span.range()), src.get(hi.span.range()))
        {
            head += &format!(" in {}..{}", lo.trim(), hi.trim());
        }
        parts.push(head);
        // The function its value calls last (an expression node's subtitle
        // is `expression`, #85).
        let op = stmt.map_or_else(|| n.op.clone(), |s| crate::graph::op_of(&s.value));
        if let Some(b) = builtin(&op).or_else(|| user_fn(file, src, &op)) {
            parts.push(b);
        }
    }
    if let Some(d) = &n.doc {
        parts.push(d.clone());
    }
    Some(parts.join("\n\n"))
}

/// The statement defining the top-level name at byte `at` of `src` (parsed
/// as `file`): a `fn`, param, `let` or block, for "go to definition" (`gd`).
/// `b.out` goes to block `b`. `None` on anything else: a builtin, a local
/// name inside a block or `fn` body, a named argument, an attribute.
pub fn definition(file: &File, src: &str, at: usize) -> Option<usize> {
    let tokens = lex(src).tokens;
    let k = tokens.iter().position(|t| {
        (t.span.start as usize) <= at && at <= t.span.end as usize && t.tok == Tok::Ident
    })?;
    let t = &tokens[k];
    let name = src.get(t.span.range())?;
    let prev = k.checked_sub(1).map(|j| tokens[j].tok);
    let next = tokens.get(k + 1).map(|t| t.tok);
    let in_attr = file
        .stmts
        .iter()
        .flat_map(|s| s.attr_groups.iter())
        .any(|g| g.start <= t.span.start && t.span.end <= g.end);
    if in_attr || next == Some(Tok::Eq) {
        return None;
    }
    // `b.out`: the block; any other `.name` is a method call.
    if prev == Some(Tok::Dot) {
        let base = k.checked_sub(2).map(|j| &tokens[j])?;
        let base_name = src.get(base.span.range())?;
        let block = file
            .stmts
            .iter()
            .position(|s| s.kind == StmtKind::Block && s.name.name == base_name);
        if let Some(b) = block
            && file.stmts[b]
                .block
                .as_ref()
                .is_some_and(|b| b.output(name).is_some())
        {
            return Some(b);
        }
    }
    // Names local to the block or `fn` around it shadow top-level ones.
    if let Some(s) = file
        .stmts
        .iter()
        .find(|s| s.span.start <= t.span.start && t.span.end <= s.span.end)
    {
        let local = match (&s.block, &s.func) {
            (Some(b), _) => {
                b.body.start <= t.span.start
                    && (b.inputs.iter().any(|i| i.name.name == name)
                        || b.lets.iter().any(|l| l.name.name == name))
                    || b.inputs.iter().any(|i| i.name.span == t.span)
                    || b.outputs.iter().any(|o| o.name.span == t.span)
            }
            (None, Some(f)) => {
                f.params.iter().any(|p| p.name.name == name)
                    || f.lets.iter().any(|l| l.name.name == name)
            }
            _ => false,
        };
        if local {
            return None;
        }
    }
    file.stmts.iter().position(|s| {
        s.name.name == name
            && matches!(
                s.kind,
                StmtKind::Fn | StmtKind::Param | StmtKind::Let | StmtKind::Block
            )
    })
}

/// The node a top-level definition of `name` is drawn as.
fn node_named(g: &Graph, name: &str) -> Option<usize> {
    g.nodes.iter().position(|n: &Node| {
        n.name == name
            && (matches!(
                n.kind,
                Some(StmtKind::Param | StmtKind::Let | StmtKind::Block)
            ) || n.broken.is_some())
    })
}

/// The tooltip for the identifier at byte `at` of `src` (parsed as `file`,
/// drawn as `g`): the node it names (a param, `let`, block or `out`), the
/// builtin it calls, an implicit value, or a block's own input. `None` on
/// anything else: a swizzle, a named argument, an attribute, a body `let`.
pub fn ident(g: &Graph, file: &File, src: &str, at: usize) -> Option<String> {
    let tokens = lex(src).tokens;
    let k = tokens
        .iter()
        .position(|t| (t.span.start as usize) <= at && at < t.span.end as usize)?;
    let t = &tokens[k];
    if t.tok != Tok::Ident {
        return None;
    }
    let name = src.get(t.span.range())?;
    let prev = k.checked_sub(1).map(|j| tokens[j].tok);
    let next = tokens.get(k + 1).map(|t| t.tok);
    // Attribute names and arguments are editor metadata.
    let in_attr = file
        .stmts
        .iter()
        .flat_map(|s| s.attr_groups.iter())
        .any(|g| g.start <= t.span.start && t.span.end <= g.end);
    if in_attr {
        return None;
    }
    // The statement it is in, if any.
    let si = file
        .stmts
        .iter()
        .position(|s| s.span.start <= t.span.start && t.span.end <= s.span.end);
    if let Some(si) = si {
        let s = &file.stmts[si];
        // A `fn`'s own name, its parameters and its body (a closed scope).
        if let Some(f) = &s.func {
            if s.name.span == t.span {
                return user_fn(file, src, name);
            }
            if prev == Some(Tok::Dot) {
                return builtin(name).or_else(|| user_fn(file, src, name));
            }
            let param = f.params.iter().find(|p| p.name.name == name);
            let declared = param.is_some_and(|p| p.name.span == t.span);
            // A named argument, or a body `let`'s own name.
            if next == Some(Tok::Eq) && !declared || f.lets.iter().any(|l| l.name.name == name) {
                return None;
            }
            if let Some(p) = param {
                let ty =
                    p.ty.as_ref()
                        .map_or(String::new(), |t| format!(": {}", t.name));
                let default = p
                    .default
                    .as_ref()
                    .and_then(|d| src.get(d.span.range()))
                    .map_or(String::new(), |d| format!(" = {}", squash(d, 40)));
                return Some(format!(
                    "{name}{ty}{default}
parameter of fn {}",
                    s.name.name
                ));
            }
            return builtin(name)
                .or_else(|| user_fn(file, src, name))
                .or_else(|| implicit(name));
        }
        // The name a statement defines: its own node.
        if s.name.span == t.span {
            return g
                .nodes
                .iter()
                .position(|n| n.stmt == Some(si) && n.kind == Some(s.kind))
                .and_then(|i| node(g, i, file, src));
        }
        if let Some(b) = &s.block {
            let me = g.nodes.iter().position(|n| n.stmt == Some(si))?;
            // A header input or output name: that port.
            if let Some(k) = b.inputs.iter().position(|inp| inp.name.span == t.span) {
                let p = g.nodes[me].inputs.get(k)?;
                let bound = binding(g, me, k).map_or(String::new(), |b| format!(" = {b}"));
                return Some(format!(
                    "{}{}{bound}\ninput of block {}",
                    p.name,
                    typed(p.ty),
                    s.name.name
                ));
            }
            if let Some(p) = b
                .outputs
                .iter()
                .position(|o| o.name.span == t.span)
                .and_then(|k| g.nodes[me].outputs.get(k))
            {
                return Some(format!(
                    "{}{}\noutput of block {}",
                    p.name,
                    typed(p.ty),
                    s.name.name
                ));
            }
            // Inside the body, names are the block's inputs and lets (a
            // closed scope); builtins and implicit values are as anywhere.
            if b.body.start <= t.span.start && t.span.end <= b.body.end {
                if next == Some(Tok::Eq) {
                    return None;
                }
                if let Some(k) = b.inputs.iter().position(|inp| inp.name.name == name) {
                    let p = g.nodes[me].inputs.get(k)?;
                    let bound = binding(g, me, k).map_or(String::new(), |b| format!(" = {b}"));
                    return Some(format!(
                        "{}{}{bound}\ninput of block {}",
                        p.name,
                        typed(p.ty),
                        s.name.name
                    ));
                }
                if b.lets.iter().any(|l| l.name.name == name) {
                    return None;
                }
                return builtin(name)
                    .or_else(|| user_fn(file, src, name))
                    .or_else(|| implicit(name));
            }
        }
    }
    // `a.b`: a method call names a builtin; anything else after a dot (a
    // block output, a swizzle) is not a name of its own.
    if prev == Some(Tok::Dot) {
        return builtin(name).or_else(|| user_fn(file, src, name));
    }
    // A named argument (`freq=4`) or a binding's input name.
    if next == Some(Tok::Eq) {
        return None;
    }
    if let Some(i) = node_named(g, name) {
        return node(g, i, file, src);
    }
    builtin(name)
        .or_else(|| user_fn(file, src, name))
        .or_else(|| implicit(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCKS: &str = crate::graph::tests::BLOCKS;

    fn tip(src: &str, needle: &str, nth: usize) -> Option<String> {
        let c = crate::doc::compile_at(src, 16);
        let g = crate::graph::build(src, &c);
        let at = src
            .match_indices(needle)
            .nth(nth)
            .unwrap_or_else(|| panic!("no {needle} #{nth}"))
            .0;
        ident(&g, &c.file, src, at + 1)
    }

    fn node_tip(src: &str, name: &str) -> String {
        let c = crate::doc::compile_at(src, 16);
        let g = crate::graph::build(src, &c);
        let i = g.nodes.iter().position(|n| n.name == name).unwrap();
        node(&g, i, &c.file, src).unwrap()
    }

    #[test]
    fn builtins_show_signature_doc_and_category() {
        let t = builtin("fbm").unwrap();
        assert!(
            t.starts_with("fbm(\n    p: vec2 = uv,\n    freq: float = 4,"),
            "{t}"
        );
        assert!(t.contains(") -> float"), "{t}");
        assert!(t.contains(builtins::lookup("fbm")[0].doc), "{t}");
        assert!(t.ends_with("category: noise"), "{t}");
        // A short signature stays on one line.
        let t = builtin("length").unwrap();
        assert!(t.lines().next().unwrap().starts_with("length("), "{t}");
        assert!(!t.lines().next().unwrap().ends_with('('), "{t}");
        assert_eq!(builtin("nope"), None);
        // Overloads are listed one signature each.
        let n = builtins::lookup("round").len();
        assert!(n > 1);
        let t = builtin("round").unwrap();
        assert!(t.matches("round(").count() >= n, "{t}");
    }

    #[test]
    fn implicit_values_explain_themselves() {
        assert!(implicit("uv").unwrap().starts_with("uv: vec2"));
        assert!(implicit("texel").unwrap().contains("one pixel"));
        assert!(implicit("tau").is_some() && implicit("pi").is_some());
        assert_eq!(implicit("x"), None);
        assert_eq!(node_tip(BLOCKS, "uv"), implicit("uv").unwrap());
    }

    #[test]
    fn nodes_show_their_kind() {
        // A block: its header with types and bindings, wires by source.
        let t = node_tip(BLOCKS, "shade");
        assert!(t.starts_with("block shade(\n"), "{t}");
        for line in [
            "    h: float = terrain.height,",
            "    p: vec2 = uv,",
            "    soft: float = 0.004,",
            "    k: float = sea * 2,",
            ") -> (c: color, d: sdf)",
        ] {
            assert!(t.contains(line), "{line} in\n{t}");
        }
        // A param: type, value and range.
        assert_eq!(node_tip(BLOCKS, "scale"), "param scale: int = 6 in 1..32");
        assert_eq!(node_tip(BLOCKS, "sea"), "param sea: float = 0.45");
        // A let: type and expression, then the builtin it calls.
        let t = node_tip(BLOCKS, "warp");
        assert!(
            t.starts_with("let warp: vec2 = curl(uv, freq=3) * 0.02"),
            "{t}"
        );
        let t = node_tip(BLOCKS, "lit");
        assert!(
            t.starts_with("let lit: float = terrain.height.at(uv + warp)\n\nat("),
            "{t}"
        );
        // An out: its type and expression.
        assert_eq!(node_tip(BLOCKS, "albedo"), "out albedo: color = shade.c");
        // `#[doc]` comes last.
        let src = "#[doc(\"Base height.\")]\nlet h = fbm(uv)\nout o = h\n";
        let t = node_tip(src, "h");
        assert!(t.starts_with("let h: float = fbm(uv)\n\nfbm("), "{t}");
        assert!(t.ends_with("\n\nBase height."), "{t}");
        let src = "#[doc(\"Rocks.\")]\nblock r(a: float = 1.0) -> o: float { a }\nout x = r\n";
        assert_eq!(
            node_tip(src, "r"),
            "block r(a: float = 1.0) -> o: float\n\nRocks."
        );
    }

    #[test]
    fn identifiers_in_code_show_what_they_name() {
        // A builtin call, a param, a let, a block, an implicit value.
        assert_eq!(tip(BLOCKS, "curl(", 0), builtin("curl"));
        assert_eq!(tip(BLOCKS, "scale", 1), Some(node_tip(BLOCKS, "scale")));
        assert_eq!(tip(BLOCKS, "warp", 1), Some(node_tip(BLOCKS, "warp")));
        assert_eq!(
            tip(BLOCKS, "terrain.coast", 0),
            Some(node_tip(BLOCKS, "terrain"))
        );
        assert_eq!(tip(BLOCKS, "uv", 0), implicit("uv"));
        // The name a statement defines is its own node, an `out` included.
        assert_eq!(tip(BLOCKS, "coast =", 0), Some(node_tip(BLOCKS, "coast")));
        // A method call names a builtin; an output after a dot names nothing.
        assert_eq!(tip(BLOCKS, ".at(", 0), builtin("at"));
        assert_eq!(tip(BLOCKS, "height.at", 0), None);
        // A named argument is not a reference.
        assert_eq!(tip(BLOCKS, "freq=3", 0), None);
        // Block headers and bodies: inputs are ports; body lets are local.
        let t = tip(BLOCKS, "soft:", 0).unwrap();
        assert_eq!(t, "soft: float = 0.004\ninput of block shade");
        let t = tip(BLOCKS, "freq=freq", 0);
        assert_eq!(t, None, "the argument name");
        let t = tip(BLOCKS, "freq, octaves", 0).unwrap();
        assert_eq!(t, "freq: int = scale\ninput of block terrain");
        assert_eq!(tip(BLOCKS, "h |>", 0), None);
        assert_eq!(tip(BLOCKS, "ridged", 0), builtin("ridged"));
        let t = tip(BLOCKS, "height: float", 0).unwrap();
        assert_eq!(t, "height: float\noutput of block terrain");
        // Attributes, keywords and numbers have none.
        assert_eq!(tip(BLOCKS, "pos(40", 0), None);
        assert_eq!(tip(BLOCKS, "param", 0), None);
        assert_eq!(tip(BLOCKS, "0.02", 0), None);
    }

    #[test]
    fn palette_entries_add_the_signature() {
        let items = crate::palette::items();
        let fbm = items.iter().find(|i| i.name == "fbm").unwrap();
        assert_eq!(palette(fbm), builtin("fbm").unwrap());
        let block = items.iter().find(|i| i.name == "empty block").unwrap();
        assert_eq!(palette(block), block.doc);
    }

    // ---- functions (#68) ----

    const FNS: &str = crate::graph::tests::FNS;

    #[test]
    fn fns_show_their_signature_and_doc() {
        let c = crate::doc::compile_at(FNS, 16);
        assert_eq!(
            user_fn(&c.file, FNS, "ring").unwrap(),
            "fn ring(p: vec2, r: float, w: float = 0.02) -> sdf\nA ring of radius r"
        );
        assert_eq!(user_fn(&c.file, FNS, "nope"), None);
        // A call, the fn's own name, a parameter inside it.
        let call = tip(FNS, "ring(tile", 0).unwrap();
        assert!(call.starts_with("fn ring(p: vec2"), "{call}");
        assert_eq!(tip(FNS, "ring(p", 0), Some(call.clone()));
        assert_eq!(
            tip(FNS, "tile(uv", 0).unwrap(),
            "fn tile(p: vec2, n: int) -> vec2"
        );
        assert_eq!(
            tip(FNS, " w: float", 0).unwrap(),
            "w: float = 0.02\nparameter of fn ring"
        );
        assert_eq!(tip(FNS, " n)", 0).unwrap(), "n: int\nparameter of fn tile");
        // A body let, builtins inside a fn.
        assert_eq!(tip(FNS, " q -", 0), None);
        assert!(tip(FNS, "fract", 0).unwrap().contains("category"));
        // The node that calls it shows its signature after the expression.
        let t = node_tip(FNS, "shape");
        assert!(
            t.starts_with("let shape: sdf = ring(tile(uv, 4), 0.3)"),
            "{t}"
        );
        assert!(t.contains("fn ring(p: vec2"), "{t}");
    }

    #[test]
    fn definitions() {
        let def = |src: &str, needle: &str, nth: usize| {
            let c = crate::doc::compile_at(src, 16);
            let at = src.match_indices(needle).nth(nth).unwrap().0;
            definition(&c.file, src, at + 1).map(|i| c.file.stmts[i].name.name.clone())
        };
        assert_eq!(def(FNS, "ring(tile", 0).as_deref(), Some("ring"));
        assert_eq!(def(FNS, "tile(uv", 0).as_deref(), Some("tile"));
        assert_eq!(def(FNS, "shape |>", 0).as_deref(), Some("shape"));
        assert_eq!(def(FNS, "m\n", 0).as_deref(), Some("m"));
        // Local names, builtins and named arguments have none here.
        assert_eq!(def(FNS, "q - 0.5", 0), None);
        assert_eq!(def(FNS, "r) |>", 0), None);
        assert_eq!(def(FNS, "fill", 0), None);
        let src = "param rows = 4\nblock b(r = rows) -> (h, k) {\n    (h: r, k: r)\n}\nout o = b.k * fbm(uv, octaves=2)";
        assert_eq!(def(src, "rows)", 0).as_deref(), Some("rows"));
        assert_eq!(def(src, "k *", 0).as_deref(), Some("b"));
        assert_eq!(def(src, "r, k", 0), None);
        assert_eq!(def(src, "octaves", 0), None);
    }
}
