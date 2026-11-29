//! The graph of a file as `isoline graph` sees it: compiled as the editor
//! compiles it, built with the editor's model ([`isoline_edit::graph`]), and
//! nodes found by name.

use std::path::Path;

use isoline_edit::graph::{self, Graph, Node};
use isoline_lang::ast::StmtKind;
use isoline_lang::diag::suggest;
use isoline_lang::{Compiled, Options};

/// A graph file's text, its compile and its graph.
pub struct Model {
    pub text: String,
    pub compiled: Compiled,
    pub graph: Graph,
}

impl Model {
    /// Compile `text` (of the file at `path`, whose folder image paths are
    /// relative to) and build its graph.
    pub fn new(text: String, path: Option<&Path>) -> Model {
        let compiled = compile(&text, path);
        let graph = graph::build(&text, &compiled);
        Model {
            text,
            compiled,
            graph,
        }
    }

    pub fn file(&self) -> &isoline_lang::ast::File {
        &self.compiled.file
    }

    /// Whether the text parses: wiring and adding need it, as in the editor.
    pub fn parses(&self) -> bool {
        graph::parses(&self.text, &self.compiled)
    }

    /// The error diagnostics of the compile.
    pub fn errors(&self) -> usize {
        self.compiled
            .diagnostics
            .iter()
            .filter(|d| d.is_error())
            .count()
    }

    /// The node `spec` names; see [`find`].
    pub fn find(&self, spec: &str) -> Result<usize, String> {
        find(&self.graph, spec)
    }

    /// The statement of the node `spec` names, refusing an implicit value's
    /// node and an error node.
    pub fn stmt(&self, spec: &str) -> Result<usize, String> {
        let i = self.find(spec)?;
        let n = &self.graph.nodes[i];
        if n.broken.is_some() {
            return Err(format!(
                "`{spec}` does not parse: it can only be moved, deleted or edited"
            ));
        }
        n.stmt
            .ok_or_else(|| format!("`{spec}` is an input node, not a statement"))
    }
}

/// Compile for the edits' checks: the editor's thumbnail size, with image
/// inputs read relative to the graph's folder.
pub fn compile(text: &str, path: Option<&Path>) -> Compiled {
    isoline_lang::compile(
        text,
        &Options {
            width: 16,
            height: 16,
            images: crate::images_for(path),
            ..Options::default()
        },
    )
}

/// How a node is named on the command line and in JSON: its name, or for
/// an implicit value's own node `uv@CONSUMER` (#94), or `uv~ID` for a
/// transient one.
pub fn display_name(n: &Node) -> String {
    match (&n.instance, n.transient) {
        (Some(inst), _) => format!("{}@{}", n.name, inst.owner_name),
        (None, Some(id)) => format!("{}~{id}", n.name),
        (None, None) => n.name.clone(),
    }
}

/// [`display_name`], with `out:` before an `out` that shares its name with
/// another node (`out:height`), so [`find`] takes it back to that node.
pub fn spec_name(g: &Graph, n: &Node) -> String {
    let shared = n.kind == Some(StmtKind::Out)
        && g.nodes
            .iter()
            .any(|o| o.name == n.name && o.kind != Some(StmtKind::Out) && o.instance.is_none());
    if shared {
        format!("out:{}", n.name)
    } else {
        display_name(n)
    }
}

/// The keyword of a node's kind: `param`, `let`, `block`, `out`, the
/// implicit value's name (`uv`, `texel`), or `error` for a statement that
/// does not parse.
pub fn kind_name(n: &Node) -> &str {
    match n.kind {
        Some(k) => k.keyword(),
        None if n.broken.is_some() => "error",
        None => &n.name,
    }
}

/// The node `spec` names: `NAME`, `KIND:NAME` to pick one of a `let` and an
/// `out` that share a name (`out:height`), or `uv@CONSUMER` for an implicit
/// value's own node. A bare name that is both a statement and an `out`
/// means the statement.
pub fn find(g: &Graph, spec: &str) -> Result<usize, String> {
    let (kind, name) = match spec.split_once(':') {
        Some((k, n)) => (Some(k), n),
        None => (None, spec),
    };
    if let Some((imp, owner)) = name.split_once('@') {
        return g
            .nodes
            .iter()
            .position(|n| {
                n.name == imp && n.instance.as_ref().is_some_and(|i| i.owner_name == owner)
            })
            .ok_or_else(|| format!("no `{imp}` node of `{owner}`"));
    }
    let hits: Vec<usize> = g
        .nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| n.instance.is_none() && n.transient.is_none() && n.name == name)
        .filter(|(_, n)| kind.is_none_or(|k| kind_name(n) == k))
        .map(|(i, _)| i)
        .collect();
    match hits.as_slice() {
        [one] => Ok(*one),
        [] => {
            let names = g
                .nodes
                .iter()
                .filter(|n| n.instance.is_none() && n.transient.is_none())
                .map(|n| n.name.as_str());
            let mut msg = format!("no node named `{name}`");
            if let Some(s) = suggest(name, names) {
                msg.push_str(&format!("; did you mean `{s}`?"));
            }
            Err(msg)
        }
        many => {
            let not_out: Vec<usize> = many
                .iter()
                .copied()
                .filter(|&i| g.nodes[i].kind != Some(StmtKind::Out))
                .collect();
            match not_out.as_slice() {
                [one] => Ok(*one),
                _ => Err(format!(
                    "`{name}` names {} nodes; write KIND:{name} (one of {})",
                    many.len(),
                    many.iter()
                        .map(|&i| kind_name(&g.nodes[i]))
                        .collect::<Vec<_>>()
                        .join(", ")
                )),
            }
        }
    }
}

/// Node `node`'s input port `arg`, by name as the editor labels the row (an
/// expression node's literal operand rows by their place, `#1`, `#2`, …). An
/// expression node's row may also be named by its place, wired or not: that
/// tells two uses of one name apart (#180). A place starts with `#`, which
/// no name does, so a name and a place never mean two rows (#187).
pub fn input(g: &Graph, node: usize, arg: &str) -> Result<usize, String> {
    let n = &g.nodes[node];
    let named: Vec<usize> = (0..n.inputs.len())
        .filter(|&k| n.inputs[k].name == arg)
        .collect();
    let expr = matches!(n.form, graph::Form::Expr(_));
    let place = || (0..n.inputs.len()).find(|&k| isoline_edit::args::operand_label(k) == arg);
    if let [k] = named[..] {
        return Ok(k);
    }
    if expr && let Some(k) = place() {
        return Ok(k);
    }
    if named.len() > 1 {
        let places: Vec<String> = named
            .iter()
            .map(|&k| format!("`{}`", isoline_edit::args::operand_label(k)))
            .collect();
        return Err(format!(
            "`{}` reads `{arg}` more than once: name the row by its place ({})",
            display_name(n),
            places.join(", ")
        ));
    }
    Err({
        let names: Vec<&str> = n.inputs.iter().map(|p| p.name.as_str()).collect();
        if names.is_empty() {
            format!("`{}` has no input rows", display_name(n))
        } else {
            format!(
                "`{}` has no input `{arg}` (it has {})",
                display_name(n),
                names.join(", ")
            )
        }
    })
}

/// Node `node`'s output port `out`, by name; `None` is its first.
pub fn output(g: &Graph, node: usize, out: Option<&str>) -> Result<usize, String> {
    let n = &g.nodes[node];
    match out {
        None if n.outputs.is_empty() => Err(format!("`{}` has no outputs", display_name(n))),
        None => Ok(0),
        Some(o) => n.outputs.iter().position(|p| p.name == o).ok_or_else(|| {
            let names: Vec<&str> = n.outputs.iter().map(|p| p.name.as_str()).collect();
            format!(
                "`{}` has no output `{o}` (it has {})",
                display_name(n),
                names.join(", ")
            )
        }),
    }
}

/// `NODE.PORT` split at its first dot.
pub fn port_spec(spec: &str) -> (&str, Option<&str>) {
    match spec.split_once('.') {
        Some((n, p)) => (n, Some(p)),
        None => (spec, None),
    }
}
