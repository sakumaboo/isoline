//! `isoline nodes`: the builtin catalogue, or the blocks and `fn`s of a
//! graph file (#100).

use std::path::Path;

use isoline_lang::ast::{self, Stmt, StmtKind};
use isoline_lang::builtins::{Builtin, CATALOGUE, Category, lookup, names};
use isoline_lang::diag::suggest;
use isoline_lang::{BlockInfo, Options};
use serde_json::{Value, json};

use super::display_path;
use crate::term::{MessageFormat, Term};
use crate::{EXIT_IO, EXIT_USAGE};

#[derive(clap::Args, Clone, Debug, Default)]
pub struct NodesArgs {
    /// A builtin's name, or a graph file (`.isoline`) to list its blocks and `fn`s
    target: Option<String>,
    /// With a graph file: the block or `fn` to show
    name: Option<String>,
    /// List only the builtins whose name or doc contains TEXT (any case); an
    /// operator symbol (+ - * / %) lists its operator nodes
    #[arg(long, value_name = "TEXT")]
    search: Option<String>,
    /// List only the builtins of this category
    #[arg(long, value_parser = clap::builder::PossibleValuesParser::new(category_names()))]
    category: Option<String>,
    /// Print the builtin catalogue as Markdown (for docs)
    #[arg(long)]
    markdown: bool,
    /// Print JSON instead of text
    #[arg(long)]
    json: bool,
}

pub fn run(args: &NodesArgs) -> u8 {
    let term = Term::new(MessageFormat::Human);
    let file = args
        .target
        .as_deref()
        .filter(|t| Path::new(t).extension().is_some_and(|e| e == "isoline"));
    match (file, &args.name) {
        (Some(_), _) if args.markdown => {
            term.verb(
                "error",
                "--markdown prints the builtin catalogue; it takes no file",
            );
            EXIT_USAGE
        }
        (Some(f), name) => graph(&term, Path::new(f), name.as_deref(), args.json),
        (None, Some(_)) => {
            term.verb(
                "error",
                "`isoline nodes FILE NAME` takes a graph file (`.isoline`) first",
            );
            EXIT_USAGE
        }
        (None, None) if args.markdown => {
            out!("{}", markdown_catalogue());
            0
        }
        (None, None) => builtins(&term, args),
    }
}

fn category_names() -> Vec<&'static str> {
    Category::ALL.iter().map(|c| c.name()).collect()
}

/// Synonyms from other tools for builtins (`voronoi` is `worley` here).
const SYNONYMS: &[(&str, &[&str])] = &[
    ("voronoi", &["worley", "worley_edge"]),
    ("cellular", &["worley", "worley_edge"]),
    ("cells", &["worley", "worley_edge"]),
    ("noise", &["perlin", "simplex", "fbm"]),
    ("turbulence", &["billow", "ridged"]),
    ("gaussian", &["blur"]),
    ("lerp", &["mix"]),
    ("threshold", &["step", "smoothstep"]),
    ("ramp", &["gradient_map"]),
    ("colorize", &["gradient_map"]),
    ("tile", &["repeat"]),
    ("erosion", &["erode_hydraulic", "erode_thermal"]),
    ("normal", &["normal_from_height"]),
    ("normalmap", &["normal_from_height"]),
    ("ao", &["ao_from_height"]),
    ("random", &["rand"]),
];

/// Up to three of `names` that `query` may have meant: a synonym from
/// other tools (`voronoi` → `worley`), the closest by spelling, then the
/// names that contain it.
pub fn similar<'a>(query: &str, names: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let names: Vec<&str> = names.into_iter().collect();
    let q = query.trim().to_lowercase();
    let mut out: Vec<String> = Vec::new();
    let mut push = |n: &str| {
        if names.contains(&n) && !out.iter().any(|o| o == n) && out.len() < 3 {
            out.push(n.to_string());
        }
    };
    for (word, to) in SYNONYMS {
        if q == *word {
            to.iter().for_each(|n| push(n));
        }
    }
    if let Some(s) = suggest(&q, names.iter().copied()) {
        push(s);
    }
    if q.len() >= 3 {
        for n in &names {
            if n.contains(q.as_str()) {
                push(n);
            }
        }
    }
    out
}

fn builtin_json(b: &Builtin) -> Value {
    json!({
        "kind": "builtin", "name": b.name, "category": b.category.name(),
        "signature": b.signature(), "doc": b.doc,
    })
}

/// A block or `fn` of a graph file, as `isoline nodes FILE` shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub kind: StmtKind,
    pub name: String,
    /// `block NAME(IN: TYPE = BINDING, …) -> OUT: TYPE` (types inferred where
    /// not written), or `fn NAME(P: TYPE = DEFAULT, …) -> TYPE`.
    pub signature: String,
    pub doc: Option<String>,
    /// 1-based line of the item's keyword.
    pub line: usize,
    /// The ports: `inputs` and `outputs` of a block, `params` and `returns`
    /// of a `fn`.
    pub ports: Value,
}

/// `src`'s text at `span`, whitespace collapsed.
fn text(src: &str, span: isoline_lang::Span) -> String {
    src.get(span.range())
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn line_of(src: &str, offset: usize) -> usize {
    src.get(..offset).map_or(0, |s| s.matches('\n').count()) + 1
}

fn block_item(s: &Stmt, b: &ast::Block, info: Option<&BlockInfo>, src: &str) -> Item {
    let name = &s.name.name;
    let ty = |written: &Option<ast::Ident>, inferred: Option<isoline_core::Type>| {
        written
            .as_ref()
            .map(|t| t.name.clone())
            .or_else(|| inferred.map(|t| t.name().to_string()))
    };
    let inputs: Vec<(String, Option<String>, Option<String>)> = b
        .inputs
        .iter()
        .map(|i| {
            let inferred = info
                .and_then(|b| b.inputs.iter().find(|x| x.name == i.name.name))
                .and_then(|x| x.ty);
            (
                i.name.name.clone(),
                ty(&i.ty, inferred),
                i.binding.as_ref().map(|e| text(src, e.span)),
            )
        })
        .collect();
    let outputs: Vec<(String, Option<String>)> = b
        .outputs
        .iter()
        .map(|o| {
            let inferred = info
                .and_then(|b| b.outputs.iter().find(|x| x.name == o.name.name))
                .and_then(|x| x.ty);
            (o.name.name.clone(), ty(&o.ty, inferred))
        })
        .collect();
    let typed = |n: &str, t: &Option<String>| match t {
        Some(t) => format!("{n}: {t}"),
        None => n.to_string(),
    };
    let ins: Vec<String> = inputs
        .iter()
        .map(|(n, t, d)| match d {
            Some(d) => format!("{} = {d}", typed(n, t)),
            None => typed(n, t),
        })
        .collect();
    let outs: Vec<String> = outputs.iter().map(|(n, t)| typed(n, t)).collect();
    let outs = match outs.as_slice() {
        [one] => one.clone(),
        _ => format!("({})", outs.join(", ")),
    };
    Item {
        kind: StmtKind::Block,
        name: name.clone(),
        signature: format!("block {name}({}) -> {outs}", ins.join(", ")),
        doc: s.doc().map(str::to_string),
        line: line_of(src, s.span.start as usize),
        ports: json!({
            "inputs": inputs.iter().map(|(n, t, d)| json!({"name": n, "type": t, "binding": d})).collect::<Vec<_>>(),
            "outputs": outputs.iter().map(|(n, t)| json!({"name": n, "type": t})).collect::<Vec<_>>(),
        }),
    }
}

fn fn_item(s: &Stmt, f: &ast::FnDef, src: &str) -> Item {
    let name = &s.name.name;
    Item {
        kind: StmtKind::Fn,
        name: name.clone(),
        signature: f.signature(name, src),
        doc: s.doc().map(str::to_string),
        line: line_of(src, s.span.start as usize),
        ports: json!({
            "params": f.params.iter().map(|p| json!({
                "name": p.name.name,
                "type": p.ty.as_ref().map(|t| &t.name),
                "default": p.default.as_ref().map(|d| text(src, d.span)),
            })).collect::<Vec<_>>(),
            "returns": f.ret.name,
        }),
    }
}

/// The blocks and `fn`s of graph source `src` (read from `path`), in source
/// order. A block type that is not written is the checker's, when it got
/// that far.
pub fn items(src: &str, path: Option<&Path>) -> Vec<Item> {
    let opts = Options {
        width: 16,
        height: 16,
        images: crate::images_for(path),
        ..Options::default()
    };
    let c = isoline_lang::compile(src, &opts);
    c.file
        .stmts
        .iter()
        .enumerate()
        .filter_map(|(i, s)| match (s.kind, &s.block, &s.func) {
            (StmtKind::Block, Some(b), _) => {
                Some(block_item(s, b, c.blocks.iter().find(|b| b.stmt == i), src))
            }
            (StmtKind::Fn, _, Some(f)) => Some(fn_item(s, f, src)),
            _ => None,
        })
        .collect()
}

fn item_json(it: &Item, file: &str) -> Value {
    let mut v = json!({
        "kind": it.kind.keyword(), "name": it.name, "signature": it.signature,
        "doc": it.doc, "file": file, "line": it.line,
    });
    if let (Some(o), Some(ports)) = (v.as_object_mut(), it.ports.as_object()) {
        o.extend(ports.clone());
    }
    v
}

/// `isoline nodes FILE [NAME]`.
fn graph(term: &Term, path: &Path, name: Option<&str>, as_json: bool) -> u8 {
    let shown = display_path(path);
    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            term.verb("error", format!("{shown}: {e}"));
            return EXIT_IO;
        }
    };
    let all = items(&src, Some(path));
    let Some(name) = name else {
        if as_json {
            let v: Vec<Value> = all.iter().map(|i| item_json(i, &shown)).collect();
            outln!("{}", json!({"file": shown, "nodes": v}));
            return 0;
        }
        for (kind, title) in [(StmtKind::Block, "blocks"), (StmtKind::Fn, "fns")] {
            let of: Vec<&Item> = all.iter().filter(|i| i.kind == kind).collect();
            if of.is_empty() {
                continue;
            }
            outln!("{}", term.dim(&format!("── {title} ")));
            for it in of {
                outln!("  {}", it.signature);
                if let Some(d) = &it.doc {
                    outln!("      {}", term.dim(d));
                }
            }
        }
        if all.is_empty() {
            outln!("{}", term.dim(&format!("{shown} has no blocks or fns")));
        }
        return 0;
    };
    let found: Vec<&Item> = all.iter().filter(|i| i.name == name).collect();
    if found.is_empty() {
        let mut msg = format!("{shown}: no block or fn named `{name}`");
        if let Some(s) = suggest(name, all.iter().map(|i| i.name.as_str())) {
            msg.push_str(&format!("; did you mean `{s}`?"));
        } else if !all.is_empty() {
            let names: Vec<&str> = all.iter().map(|i| i.name.as_str()).collect();
            msg.push_str(&format!(" (it has: {})", names.join(", ")));
        }
        term.verb("error", msg);
        return EXIT_USAGE;
    }
    if as_json {
        let v: Vec<Value> = found.iter().map(|i| item_json(i, &shown)).collect();
        outln!("{}", Value::Array(v));
        return 0;
    }
    for it in found {
        outln!("{}", it.signature);
        outln!(
            "  {}",
            term.dim(&format!("{} · {shown}:{}", it.kind.keyword(), it.line))
        );
        if let Some(d) = &it.doc {
            outln!("  {d}");
        }
        outln!();
    }
    0
}

/// `isoline nodes [NAME] [--search TEXT] [--category C]`: the builtin
/// catalogue (or the part the filters keep), or one builtin.
fn builtins(term: &Term, args: &NodesArgs) -> u8 {
    let as_json = args.json;
    let filtered = args.search.is_some() || args.category.is_some();
    if filtered && args.target.is_some() {
        term.verb(
            "error",
            "--search and --category filter the whole catalogue; give no NAME",
        );
        return EXIT_USAGE;
    }
    let needle = args.search.as_deref().map(str::to_lowercase);
    let keep = |b: &&Builtin| {
        args.category
            .as_deref()
            .is_none_or(|c| b.category.name() == c)
            && needle.as_deref().is_none_or(|t| {
                b.name.to_lowercase().contains(t) || b.doc.to_lowercase().contains(t)
            })
    };
    // An operator symbol stands for its operator nodes, as in the editor's
    // add-node list (#166).
    let ops = match (&args.search, &args.category) {
        (Some(t), None) => isoline_edit::palette::operator(t),
        _ => &[],
    };
    match args.target.as_deref() {
        None if as_json => {
            let mut all: Vec<Value> = ops
                .iter()
                .map(|(name, form)| json!({"name": name, "category": "operator", "form": form}))
                .collect();
            all.extend(CATALOGUE.iter().filter(keep).map(builtin_json));
            outln!("{}", Value::Array(all));
            0
        }
        None => {
            if !ops.is_empty() {
                outln!("{}", term.dim("── operator "));
                for (name, form) in ops {
                    outln!("  {form:<8} {name}");
                }
            }
            for cat in Category::ALL {
                let of: Vec<&Builtin> = CATALOGUE
                    .iter()
                    .filter(|b| b.category == cat)
                    .filter(keep)
                    .collect();
                if of.is_empty() && filtered {
                    continue;
                }
                outln!("{}", term.dim(&format!("── {} ", cat.name())));
                for b in of {
                    outln!("  {}", b.signature());
                }
            }
            0
        }
        Some(n) => {
            let found = lookup(n);
            if found.is_empty() {
                let mut msg = format!("no builtin named `{n}`");
                let close = similar(n, names());
                if !close.is_empty() {
                    msg.push_str(&format!(
                        "; did you mean {}?",
                        crate::cmd::graph::edit::or_list(&close)
                    ));
                }
                term.verb("error", msg);
                return EXIT_USAGE;
            }
            if as_json {
                let all: Vec<Value> = found.into_iter().map(builtin_json).collect();
                outln!("{}", Value::Array(all));
                return 0;
            }
            for b in found {
                outln!("{}", b.signature());
                outln!("  {}", term.dim(b.category.name()));
                outln!("  {}", b.doc);
                outln!();
            }
            0
        }
    }
}

/// The builtin catalogue as Markdown, grouped by category.
pub fn markdown_catalogue() -> String {
    let mut s = String::from(
        "# Builtins\n\n\
         <!-- Generated by `isoline nodes --markdown > docs/reference/builtins.md`; do not edit by hand.\n     \
         A test fails when this file is out of date with the catalogue. -->\n\n\
         Every function available in `.isoline` graphs. Arguments with a default can be\n\
         omitted; any argument can be passed by name (`fbm(uv, octaves=6)`). The first\n\
         argument can be piped (`h |> invert`) or used as a method receiver (`f.at(q)`).\n\
         `isoline nodes NAME` prints the same information in a terminal. The conventions\n\
         builtins share (value ranges, seeds, where shapes are centred) are in\n\
         [the language reference](language.md#builtin-conventions).\n\n",
    );
    // Index, with GitHub-style anchors (repeated headings get `-1`, `-2`, …).
    let mut seen: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for cat in Category::ALL {
        let links: Vec<String> = CATALOGUE
            .iter()
            .filter(|b| b.category == cat)
            .map(|b| {
                let n = seen.entry(b.name).or_insert(0);
                let anchor = if *n == 0 {
                    b.name.to_string()
                } else {
                    format!("{}-{n}", b.name)
                };
                *n += 1;
                format!("[`{}`](#{anchor})", b.name)
            })
            .collect();
        if !links.is_empty() {
            s.push_str(&format!("- **{}**: {}\n", cat.name(), links.join(" · ")));
        }
    }
    for cat in Category::ALL {
        s.push_str(&format!("\n## {}\n\n", cat.name()));
        for b in CATALOGUE.iter().filter(|b| b.category == cat) {
            s.push_str(&format!(
                "### `{}`\n\n```text\n{}\n```\n\n{}\n\n",
                b.name,
                b.signature(),
                b.doc
            ));
        }
    }
    s
}

#[cfg(test)]
mod tests {
    /// docs/reference/builtins.md is generated from the catalogue; keep them in sync.
    /// Regenerate with `ISOLINE_BLESS=1 cargo test -p isoline-cli nodes_doc`.
    #[test]
    fn nodes_doc_is_up_to_date() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/reference/builtins.md");
        let want = super::markdown_catalogue();
        if std::env::var_os("ISOLINE_BLESS").is_some() {
            std::fs::write(&path, &want).unwrap();
        }
        let have = std::fs::read_to_string(&path)
            .unwrap_or_default()
            .replace("\r\n", "\n");
        assert!(
            have == want,
            "docs/reference/builtins.md is stale: run `ISOLINE_BLESS=1 cargo test -p isoline-cli nodes_doc`"
        );
    }
}
