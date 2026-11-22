//! Wiring edits as the canvas requests them (#11, #56, #85, #97), by graph
//! indices, and the edit that removes a wire.

use crate::graph::{Binding, Edge, Form, Node};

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
