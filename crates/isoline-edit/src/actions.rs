//! Wiring edits as the canvas requests them (#11, #56, #85, #97), by graph
//! indices, and the edit that removes a wire.

use std::collections::HashMap;

use isoline_lang::Compiled;
use isoline_lang::ast::File;

use crate::graph::{Binding, Edge, Form, Graph, Node};
use crate::{args, instances, literal, ports, refactor, wiring};

/// A wiring edit requested from the canvas (graph indices).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wire {
    /// Make output `out` of node `from` the source input of plain node `to`.
    Connect { from: usize, out: usize, to: usize },
    /// Bind input `input` of block `to` to output `out` of node `from`.
    Port {
        from: usize,
        out: usize,
        to: usize,
        input: usize,
    },
    /// Remove the wire into input `input` of block `node`.
    Disconnect { node: usize, input: usize },
    /// Remove the wire from output `out` of node `from` into plain node `to`
    /// (#56): its references there become a literal default.
    Unplug { from: usize, out: usize, to: usize },
    /// Remove the wire from output `out` of node `from` into the expression
    /// chip of call row `input` of node `to` (#85): its references in that
    /// argument become a literal default.
    UnplugRow {
        from: usize,
        out: usize,
        to: usize,
        input: usize,
    },
    /// Move the wire into input `input` of block `node` to input `to_input`
    /// of block `to`.
    Move {
        node: usize,
        input: usize,
        to: usize,
        to_input: usize,
    },
    /// Replace references to `node` inside `inside` by `node`'s input.
    Bypass { node: usize, inside: usize },
    /// Write implicit value `name` (`uv`, `texel`) into input `input` of
    /// node `to`, from the palette opened on that input (#97). It comes with
    /// an [`Adopt`] that gives `to` its own node of it.
    Implicit {
        name: &'static str,
        to: usize,
        input: usize,
    },
}

/// The edit that removes wire `e` (#56): a block input or call row reverts
/// by the #11 rules; in a call row's expression chip or an `out`, the
/// source's references become a literal by the delete rule (#17), and in an
/// expression node too, unless the wire replaced a literal operand this
/// session, which comes back (#94).
pub fn remove_wire(nodes: &[Node], e: &Edge) -> Wire {
    let t = &nodes[e.to];
    let chip = matches!(
        t.inputs.get(e.input).map(|p| &p.binding),
        Some(Binding::Chip(_))
    );
    match &t.form {
        Form::Call { .. } if chip => Wire::UnplugRow {
            from: e.from,
            out: e.out,
            to: e.to,
            input: e.input,
        },
        Form::Block | Form::Call { .. } | Form::Expr(_) => Wire::Disconnect {
            node: e.to,
            input: e.input,
        },
        _ => Wire::Unplug {
            from: e.from,
            out: e.out,
            to: e.to,
        },
    }
}

/// Whether a wire from node `from` may be dropped on the body of node `to`.
/// Expression and `out` nodes take it as their source input (the M5 rule);
/// a block or call node takes wires only on its input rows, which are
/// checked one by one ([`crate::ports`], [`crate::args`]).
pub fn can_connect(nodes: &[Node], from: usize, to: usize) -> Result<(), String> {
    let t = &nodes[to];
    if t.per_port() {
        return Err(format!(
            "drop the wire on one of `{}`'s input ports",
            t.name
        ));
    }
    if t.stmt.is_none() {
        return Err(format!("`{}` has no inputs", t.name));
    }
    if from == to {
        return Err(format!("can't connect `{}` to itself", t.name));
    }
    Ok(())
}

/// What an edit did: the new text, its undo label ("connected a → b"), and
/// a note for the status line (" · moved a above b").
#[derive(Clone, Debug, PartialEq)]
pub struct Done {
    pub text: String,
    pub label: String,
    pub note: String,
}

/// Literals replaced by a wire, by `(node, row)`: unwiring that row puts the
/// literal back (#94). The editor keeps one for its session; the CLI starts
/// empty.
pub type Replaced = HashMap<(String, String), String>;

/// A wiring edit's result: what it did, and the literal it replaced, to
/// record in [`Replaced`].
#[derive(Clone, Debug, PartialEq)]
pub struct Wired {
    pub done: Done,
    pub record: Option<((String, String), String)>,
}

/// The row name a replaced literal is recorded under, for unwiring to put
/// it back: an expression row by its place (`#1`, `#2`, …, which it keeps
/// whether wired or not, #180), another by its name.
fn record_name(n: &Node, input: usize) -> String {
    match &n.form {
        Form::Expr(_) => args::operand_label(input),
        _ => n
            .inputs
            .get(input)
            .map_or_else(String::new, |p| p.name.clone()),
    }
}

/// Apply wiring edit `w` to `text` (compiled as `compiled`, whose graph is
/// `g`): the edit every wire drawn, dropped or removed on the canvas makes,
/// and `isoline graph wire` / `unwire`.
pub fn wire(
    text: &str,
    compiled: &Compiled,
    g: &Graph,
    w: Wire,
    replaced: &Replaced,
) -> Result<Wired, String> {
    let file = &compiled.file;
    let nodes = &g.nodes;
    let name = |i: usize| nodes[i].name.clone();
    let port_name = |i: usize, k: usize| {
        format!(
            "{}.{}",
            name(i),
            nodes[i].inputs.get(k).map_or("?", |p| p.name.as_str())
        )
    };
    let mut record = None;
    let result: Result<(String, String, String), String> = match w {
        Wire::Connect { from, out, to } => match nodes[to].stmt {
            Some(s) => {
                let src = ports::source(nodes, from, out).text();
                wiring::connect(text, file, &name(from), &src, s).map(|(e, moved)| {
                    let label = format!("connected {src} → {}", name(to));
                    let note = moved
                        .map(|m| format!(" · moved {m} above {}", name(to)))
                        .unwrap_or_default();
                    (ports::finish(text, e), label, note)
                })
            }
            None => Err(format!("`{}` has no inputs", name(to))),
        },
        Wire::Port {
            from,
            out,
            to,
            input,
        } => match (nodes[to].stmt, args::row(&nodes[to], input)) {
            (Some(s), Some(row)) => {
                let src = ports::source(nodes, from, out);
                let types = (
                    nodes[from].outputs.get(out).and_then(|p| p.ty),
                    nodes[to].inputs.get(input).and_then(|p| p.ty),
                );
                let target = port_name(to, input);
                args::try_connect_row(text, compiled, &src, s, &row, types).map(|r| {
                    let key = (name(to), record_name(&nodes[to], input));
                    record = r.replaced.map(|lit| (key, lit));
                    let note = r
                        .moved
                        .map(|m| format!(" · moved {m} above {}", name(to)))
                        .unwrap_or_default();
                    (r.text, format!("connected {} → {target}", src.text()), note)
                })
            }
            _ => Err("no such input".into()),
        },
        // A block input or a call row reverts (#11, #85); an expression
        // row's references become a literal (#56).
        Wire::Disconnect { node, input } => {
            let edge = g.edges.iter().find(|e| e.to == node && e.input == input);
            match (nodes[node].stmt, args::row(&nodes[node], input), edge) {
                (Some(s), Some(row), Some(e)) => {
                    let src = ports::source(nodes, e.from, e.out);
                    let key = (name(node), record_name(&nodes[node], input));
                    let ty = nodes[node].inputs[input].ty;
                    let recorded = replaced.get(&key).map(String::as_str);
                    args::disconnect_row(text, compiled, s, &row, &src, ty, recorded).map(
                        |(t, note)| {
                            let label = format!("disconnected {}", port_name(node, input));
                            (t, label, format!(" · {note}"))
                        },
                    )
                }
                _ => Err(format!("{} is not connected", port_name(node, input))),
            }
        }
        // One wire into a call argument's expression chip (#85).
        Wire::UnplugRow {
            from,
            out,
            to,
            input,
        } => match (nodes[to].stmt, args::row(&nodes[to], input)) {
            (Some(s), Some(row)) => {
                let src = ports::source(nodes, from, out);
                let ty = nodes[to].inputs[input].ty;
                args::disconnect_row(text, compiled, s, &row, &src, ty, None).map(|(t, note)| {
                    let label = format!("disconnected {} → {}", src.text(), port_name(to, input));
                    (t, label, format!(" · {note}"))
                })
            }
            _ => Err("no such input".into()),
        },
        // A plain `let` / `out` input (#56): the reference becomes a
        // literal, as when its source is deleted (#17).
        Wire::Unplug { from, out, to } => match nodes[to].stmt {
            Some(s) => {
                let src = ports::source(nodes, from, out);
                refactor::unplug(text, compiled, s, &src.name, src.output.as_deref()).map(|u| {
                    let label = format!("disconnected {} → {}", src.text(), name(to));
                    (u.text, label, format!(" · now {}", u.literal))
                })
            }
            None => Err(format!("`{}` has no inputs", name(to))),
        },
        Wire::Move {
            node,
            input,
            to,
            to_input,
        } => match (
            nodes[node].stmt,
            nodes[to].stmt,
            args::row(&nodes[node], input),
            args::row(&nodes[to], to_input),
        ) {
            (Some(s), Some(t), Some(old_row), Some(row)) => {
                let edge = g.edges.iter().find(|e| e.to == node && e.input == input);
                match edge {
                    Some(e) => {
                        let src = ports::source(nodes, e.from, e.out);
                        let types = (
                            nodes[e.from].outputs.get(e.out).and_then(|p| p.ty),
                            nodes[to].inputs.get(to_input).and_then(|p| p.ty),
                        );
                        let key = (name(node), record_name(&nodes[node], input));
                        let old_ty = nodes[node].inputs[input].ty;
                        let recorded = replaced.get(&key).map(String::as_str);
                        let target = port_name(to, to_input);
                        args::rewire_row(
                            text,
                            compiled,
                            &src,
                            (s, &old_row),
                            t,
                            &row,
                            types,
                            (old_ty, recorded),
                        )
                        .map(|r| {
                            let key = (name(to), record_name(&nodes[to], to_input));
                            record = r.replaced.map(|lit| (key, lit));
                            let note = r
                                .moved
                                .map(|m| format!(" · moved {m} above {}", name(to)))
                                .unwrap_or_default();
                            let label = format!(
                                "moved {} → {target} (was {})",
                                src.text(),
                                port_name(node, input)
                            );
                            (r.text, label, note)
                        })
                    }
                    None => Err(format!("{} is not connected", port_name(node, input))),
                }
            }
            _ => Err("no such input".into()),
        },
        // A fresh `uv` / `texel` node from the palette opened on an
        // input (#97); `adopt` gives the consumer its own node.
        Wire::Implicit { name: v, to, input } => {
            match (nodes[to].stmt, args::row(&nodes[to], input)) {
                (Some(s), Some(row)) => {
                    let ty = nodes[to].inputs.get(input).and_then(|p| p.ty);
                    let target = port_name(to, input);
                    instances::connect_new(text, compiled, v, s, &row, ty)
                        .map(|t| (t, format!("connected {v} → {target}"), String::new()))
                }
                _ => Err("no such input".into()),
            }
        }
        Wire::Bypass { node, inside } => match nodes[inside].stmt {
            Some(s) => wiring::bypass(text, file, &name(node), s).map(|e| {
                let label = format!("bypassed {} in {}", name(node), name(inside));
                (wiring::apply(text, e), label, String::new())
            }),
            None => Err("nothing to bypass".into()),
        },
    };
    result.map(|(text, label, note)| Wired {
        done: Done { text, label, note },
        record,
    })
}

/// The edit a literal widget makes (#12, #50, #85, #94): input `input` of
/// node `n` (inputs past its last are its swatches) set to literal `lit`,
/// as its undo label (with the value, "set base.freq = 7", #141) and the new
/// text. `None` when `n` has no statement or no such swatch.
pub fn set_value(
    text: &str,
    file: &File,
    n: &Node,
    input: usize,
    lit: &str,
) -> Option<(String, Result<String, String>)> {
    let stmt = n.stmt?;
    Some(match n.inputs.get(input) {
        // A call argument (#85): written by name when it was omitted,
        // removed when set back to its default.
        Some(p) if matches!(n.form, Form::Call { .. }) => (
            format!("set {}.{} = {lit}", n.name, p.name),
            args::set_value(text, file, stmt, input, lit),
        ),
        // An expression's literal operand (#94): rewritten in place.
        Some(p) if matches!(n.form, Form::Expr(_)) => (
            format!("set {}.{} = {lit}", n.name, p.name),
            match args::row(n, input) {
                Some(args::Row::Expr(at)) => args::set_term(text, file, stmt, at, lit),
                _ => Err(format!("{}.{} is not a value", n.name, p.name)),
            },
        ),
        Some(p) => (
            format!("set {}.{} = {lit}", n.name, p.name),
            literal::set_literal(text, file, stmt, input, lit),
        ),
        // A swatch in the node's strip (#50): its colour literal's span.
        None => {
            let j = input - n.inputs.len();
            let s = n.swatches.get(j)?;
            (
                format!("set {} colour {} = {lit}", n.name, j + 1),
                literal::set_span(text, s.span, lit),
            )
        }
    })
}
