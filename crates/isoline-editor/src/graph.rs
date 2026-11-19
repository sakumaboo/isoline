//! The graph view model, derived from the AST: one node per `param`, `let`
//! and `out` (plus `uv` when referenced), edges from name references, laid
//! out in layers by dependency depth.

use std::collections::HashMap;

use isoline_lang::Span;
use isoline_lang::ast::{ExprKind, File, StmtKind};

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub name: String,
    /// `None` for the implicit `uv` node.
    pub kind: Option<StmtKind>,
    /// Statement index in the file.
    pub stmt: Option<usize>,
    pub span: Span,
    /// What the node computes, e.g. `fbm` or `*`.
    pub op: String,
    pub deps: Vec<usize>,
    pub layer: usize,
    pub row: usize,
}

impl Node {
    /// Display label, e.g. `[fbm chip]`, `(out normal)`, `[uv]`.
    pub fn label(&self) -> String {
        match self.kind {
            Some(StmtKind::Out) => format!("(out {})", self.name),
            Some(StmtKind::Param) => format!("<{}>", self.name),
            _ if self.op.is_empty() || self.op == self.name => format!("[{}]", self.name),
            _ => format!("[{} {}]", self.op, self.name),
        }
    }
}

pub fn build(file: &File) -> Vec<Node> {
    let mut nodes: Vec<Node> = Vec::new();
    let mut by_name: HashMap<String, usize> = HashMap::new();
    let mut uv: Option<usize> = None;
    for (i, s) in file.stmts.iter().enumerate() {
        if s.kind == StmtKind::Set {
            continue;
        }
        let mut deps = Vec::new();
        s.value.walk(&mut |e| {
            if let ExprKind::Name(id) = &e.kind {
                let d = if id.name == "uv" {
                    Some(*uv.get_or_insert_with(|| {
                        nodes.push(Node {
                            name: "uv".into(),
                            kind: None,
                            stmt: None,
                            span: Span::default(),
                            op: String::new(),
                            deps: Vec::new(),
                            layer: 0,
                            row: 0,
                        });
                        nodes.len() - 1
                    }))
                } else {
                    by_name.get(&id.name).copied()
                };
                if let Some(d) = d
                    && !deps.contains(&d)
                {
                    deps.push(d);
                }
            }
        });
        let op = match &s.value.kind {
            ExprKind::Call { func, .. } => func.name.clone(),
            ExprKind::Binary { op, .. } => op.symbol().to_string(),
            ExprKind::Number { .. } => String::new(),
            ExprKind::Color(_) => "#".into(),
            ExprKind::Stops(_) => "[]".into(),
            _ => String::new(),
        };
        let layer = deps.iter().map(|&d| nodes[d].layer + 1).max().unwrap_or(0);
        nodes.push(Node {
            name: s.name.name.clone(),
            kind: Some(s.kind),
            stmt: Some(i),
            span: s.span,
            op,
            deps,
            layer,
            row: 0,
        });
        if s.kind != StmtKind::Out {
            by_name
                .entry(s.name.name.clone())
                .or_insert(nodes.len() - 1);
        }
    }
    // Outputs go in the last layer so they line up on the right.
    let last = nodes.iter().map(|n| n.layer).max().unwrap_or(0);
    for n in &mut nodes {
        if n.kind == Some(StmtKind::Out) {
            n.layer = last.max(1);
        }
    }
    let mut rows: HashMap<usize, usize> = HashMap::new();
    for n in &mut nodes {
        let r = rows.entry(n.layer).or_default();
        n.row = *r;
        *r += 1;
    }
    nodes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layers_follow_dependencies() {
        let p = isoline_lang::parser::parse(
            "param k = 2\nlet a = fbm(uv, freq=k)\nlet b = a * 2\nout x = b\nout y = a",
        );
        let g = build(&p.file);
        let find = |n: &str, out: bool| {
            g.iter()
                .find(|x| x.name == n && (x.kind == Some(StmtKind::Out)) == out)
                .unwrap()
        };
        assert_eq!(find("uv", false).layer, 0);
        assert_eq!(find("k", false).layer, 0);
        assert_eq!(find("a", false).layer, 1);
        assert_eq!(find("a", false).label(), "[fbm a]");
        assert_eq!(find("b", false).layer, 2);
        assert_eq!(find("x", true).layer, 3);
        assert_eq!(find("y", true).layer, 3, "outputs align in the last layer");
        assert_eq!(find("x", true).label(), "(out x)");
    }
}
