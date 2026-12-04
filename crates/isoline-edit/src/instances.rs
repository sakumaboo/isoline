//! Instances of implicit inputs (#94, #108, docs/guides/editor.md): every
//! `uv` (or `texel`) node belongs to one consumer, the statement that reads
//! it; there is no shared node. The text stays plain `uv`; where the node
//! sits is layout, stored on the consumer as `#[uv(dx, dy)]`
//! (`#[texel(dx, dy)]` for `texel`): its top-left corner is at `(dx, dy)`
//! from the consumer's.
//!
//! - **Without the attribute** (old files, hand-written text) the consumer
//!   still has its own node, drawn at [`NEW_OFFSET`] ([`Instance::auto`]);
//!   nothing is written until it is moved.
//! - **New nodes** that read `uv` get the attribute when inserted
//!   ([`give_new`]).
//! - **Moving** an instance rewrites its offset. Moving its consumer without
//!   it leaves it where it is: the consumer's offset is rewritten (#170).
//! - **Shared nodes** (#169): instances of one value whose corners land on
//!   the same spot are drawn, selected, moved and deleted as one node with
//!   several readers. A node added or wired from a `uv` node, or a
//!   duplicated reader, joins it with [`share`]. Two readers whose nodes
//!   only meet by chance are merged the same way.
//! - **Deleting** an instance deletes it: the consumer's references to `uv`
//!   are disconnected (an argument whose default is `uv` is dropped, another
//!   reverts to its default or a typed placeholder, an expression operand
//!   becomes `vec2(0.0, 0.0)`) and the attribute is removed ([`delete`]).
//! - **Duplicating** one places a transient node beside it (below).
//! - An omitted call argument whose default is `uv` has no node: it is a
//!   dimmed default row.
//!
//! - **Transient nodes** (#97): `uv` or `texel` chosen in the palette is a
//!   node with no text, kept by the canvas for the session only and drawn
//!   with [`TRANSIENT_HINT`]. Wiring it into an input writes `uv` there and
//!   saves the node as that consumer's own instance where it stands
//!   (the editor's `canvas::adopt`), as one edit. From a vec2 input's `+` or
//!   dropped wire, the palette wires a fresh one in ([`connect_new`]).
//!
//! Every edit is a [`Change`]; [`apply`] makes a list of them one text edit,
//! so the app records one undo step per action.

use isoline_lang::ast::{AttrArg, ExprKind, File, Stmt, StmtKind};
use isoline_lang::parser::parse;

use crate::graph::{Binding, Graph, IMPLICIT, Node};
use crate::placement;

/// Where a new node's own `uv` goes, from the node's top-left corner: one
/// minimum node width (96) and a gap to its left, on the grid.
pub const NEW_OFFSET: (i64, i64) = (-160, 0);

/// The subtitle of a transient `uv` / `texel` node (#97).
pub const TRANSIENT_HINT: &str = "wire me — not saved until connected";

/// How far below a duplicated `uv` node its copy goes.
pub const DUPLICATE_STEP: f32 = 60.0;

/// An offset in canvas units: from a consumer's top-left corner to its
/// instance's.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Offset {
    pub x: f32,
    pub y: f32,
}

/// An instance node's owner: the consumer it feeds, and where it sits.
#[derive(Clone, Debug, PartialEq)]
pub struct Instance {
    /// The consumer's node index.
    pub owner: usize,
    /// The consumer's name and keyword, for the instance's node key.
    pub owner_name: String,
    pub owner_kind: &'static str,
    /// From the consumer's top-left corner to the instance's, canvas units.
    pub offset: Offset,
    /// The consumer has no `#[uv(...)]` attribute: the node is drawn at
    /// [`NEW_OFFSET`], and the attribute is written when it is moved.
    pub auto: bool,
}

/// An edit of the instance attributes of statement `owner` (deleting one is
/// [`delete`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// Give `owner` its own `name` node at `at` from its corner.
    Set {
        owner: usize,
        name: String,
        at: (i64, i64),
    },
}

/// The implicit value `name` as an `IMPLICIT` entry's `&'static str`.
fn implicit(name: &str) -> Option<&'static str> {
    IMPLICIT.iter().find(|(n, _)| *n == name).map(|(n, _)| *n)
}

/// Whether statement `s` reads implicit value `name` itself: in its value,
/// or, for a block, in an input binding (a block body has its own scope).
pub fn reads(s: &Stmt, name: &str) -> bool {
    let mut found = false;
    let mut look = |e: &isoline_lang::ast::Expr| {
        e.walk(&mut |x| {
            if matches!(&x.kind, ExprKind::Name(id) if id.name == name) {
                found = true;
            }
        })
    };
    match &s.block {
        Some(b) => b
            .inputs
            .iter()
            .filter_map(|i| i.binding.as_ref())
            .for_each(&mut look),
        None if s.kind != StmtKind::Fn => look(&s.value),
        None => {}
    }
    found
}

/// The instances statement `s` declares: each implicit `name` it reads that
/// has a well-formed `#[name(dx, dy)]` (two numbers; the last one wins), with
/// its offset.
pub fn read(s: &Stmt) -> Vec<(&'static str, (f64, f64))> {
    let mut out: Vec<(&'static str, (f64, f64))> = Vec::new();
    for a in &s.attrs {
        let Some(name) = implicit(&a.name.name) else {
            continue;
        };
        let [x, y] = a.args.as_slice() else {
            continue;
        };
        let (Some(x), Some(y)) = (number(x), number(y)) else {
            continue;
        };
        if !reads(s, name) {
            continue;
        }
        out.retain(|(n, _)| *n != name);
        out.push((name, (x, y)));
    }
    out
}

fn number(arg: &AttrArg) -> Option<f64> {
    let AttrArg::Expr(e) = arg else {
        return None;
    };
    match &e.kind {
        ExprKind::Number { value, .. } => Some(*value),
        ExprKind::Neg(x) => match x.kind {
            ExprKind::Number { value, .. } => Some(-value),
            _ => None,
        },
        _ => None,
    }
}

/// `text` with `changes` made, in order, as one string. Attribute edits never
/// add or remove statements, so statement indices hold throughout.
pub fn apply(text: &str, changes: &[Change]) -> String {
    let mut out = text.to_string();
    for c in changes {
        let file = parse(&out).file;
        out = match c {
            Change::Set { owner, name, at } => {
                let arg = format!("{}, {}", at.0, at.1);
                placement::set_attr(&out, &file, *owner, name, Some(Some(&arg)))
            }
        };
    }
    out
}

/// Wire implicit value `name` (`uv`, `texel`) into row `row` of statement
/// `to`, whose input there has type `ty` (#97): the text, checked as any
/// wiring edit. The caller adds the consumer's own node with a [`Change`].
pub fn connect_new(
    text: &str,
    compiled: &isoline_lang::Compiled,
    name: &str,
    to: usize,
    row: &crate::args::Row,
    ty: Option<isoline_core::Type>,
) -> Result<String, String> {
    let ity = IMPLICIT.iter().find(|(n, _)| *n == name).map(|(_, t)| *t);
    let src = crate::ports::Source {
        name: name.into(),
        output: None,
    };
    crate::args::try_connect_row(text, compiled, &src, to, row, (ity, ty)).map(|r| r.text)
}

/// The changes that give the statement named `name` (a `let`, `out` or
/// block just inserted) its own instance of every implicit value it reads,
/// at [`NEW_OFFSET`]. A `uv` read only by the placeholders of unwired shape
/// or field inputs (`text` is the source) gets none: the graph draws those
/// inputs as empty ports, with no `uv` node (#191).
pub fn give_new(file: &File, text: &str, name: &str) -> Vec<Change> {
    let Some(owner) = item(file, name) else {
        return Vec::new();
    };
    let s = &file.stmts[owner];
    IMPLICIT
        .iter()
        .filter(|(n, _)| reads_beyond_stand_ins(s, text, n))
        .filter(|(n, _)| !s.attrs.iter().any(|a| a.name.name == *n))
        .enumerate()
        // One below the other (`uv`, then `pi`).
        .map(|(k, (n, _))| Change::Set {
            owner,
            name: n.to_string(),
            at: (
                NEW_OFFSET.0,
                NEW_OFFSET.1 + k as i64 * DUPLICATE_STEP as i64,
            ),
        })
        .collect()
}

/// Whether statement `s` reads implicit value `name` ([`reads`]) outside
/// every call argument that is exactly an expression placeholder
/// ([`crate::palette::stand_in`]).
fn reads_beyond_stand_ins(s: &Stmt, text: &str, name: &str) -> bool {
    if s.block.is_some() || s.kind == StmtKind::Fn {
        return reads(s, name);
    }
    let stand_in = |e: &isoline_lang::ast::Expr| {
        let t = text.get(e.span.range()).unwrap_or_default();
        t == crate::palette::SDF_PLACEHOLDER || t == crate::palette::FIELD_PLACEHOLDER
    };
    let mut skip = Vec::new();
    let mut uses = Vec::new();
    s.value.walk(&mut |x| match &x.kind {
        ExprKind::Call { args, .. } => skip.extend(
            args.iter()
                .filter(|a| stand_in(&a.value))
                .map(|a| a.value.span.range()),
        ),
        ExprKind::Name(id) if id.name == name => uses.push(x.span.start as usize),
        _ => {}
    });
    uses.iter().any(|u| !skip.iter().any(|r| r.contains(u)))
}

/// The last `let`, `out`, block or other item named `name`: one just
/// inserted.
fn item(file: &File, name: &str) -> Option<usize> {
    file.stmts
        .iter()
        .rposition(|s| s.name.name == name && !matches!(s.kind, StmtKind::Set | StmtKind::Fn))
}

/// `text` with the item `name` (one just inserted or duplicated, with a
/// `#[pos]`) sharing the `value` node (`uv`, `texel`) whose top-left corner
/// is at `at` on the canvas (#169): its own instance lands exactly there, so
/// the canvas draws one node with both readers. Unchanged when the item
/// does not read `value` or has no `#[pos]`.
pub fn share(text: &str, name: &str, value: &str, at: (i64, i64)) -> String {
    let file = parse(text).file;
    let Some(owner) = item(&file, name) else {
        return text.to_string();
    };
    let s = &file.stmts[owner];
    let Some((x, y)) = placement::read_pos(s).filter(|_| reads(s, value)) else {
        return text.to_string();
    };
    let at = (at.0 - x.round() as i64, at.1 - y.round() as i64);
    apply(
        text,
        &[Change::Set {
            owner,
            name: value.into(),
            at,
        }],
    )
}

/// `text` (just changed to insert the statement `name`) with [`give_new`]'s
/// instances. The attributes go above the statement, so a byte range inside
/// it moves by the growth in length.
pub fn with_own(text: &str, name: &str) -> String {
    apply(text, &give_new(&parse(text).file, text, name))
}

/// The instance node `i` deletes as: its owner's statement and the
/// implicit value's name.
pub fn target(g: &Graph, i: usize) -> Option<(usize, String)> {
    let n = &g.nodes[i];
    let inst = n.instance.as_ref()?;
    Some((g.nodes.get(inst.owner)?.stmt?, n.name.clone()))
}

/// Del (or the menu's delete) on instance nodes, given as [`target`]s
/// (#108): for each, every wire from it into its owner is disconnected, by
/// the rules of removing that wire by hand (an argument reverts to its
/// default, so one whose default is `uv` is dropped; an expression operand
/// becomes a typed placeholder), and its attribute is removed. One text, so
/// one undo step.
pub fn delete(text: &str, targets: &[(usize, String)]) -> Result<String, String> {
    let mut out = text.to_string();
    for (stmt, name) in targets {
        // One wire at a time: each disconnect changes the statement.
        for _ in 0..32 {
            let compiled = crate::doc::compile_at(&out, 16);
            let g = crate::graph::build(&out, &compiled);
            let Some(owner) = g
                .nodes
                .iter()
                .position(|n| n.stmt == Some(*stmt) && n.broken.is_none())
            else {
                return Err(format!("{name}'s consumer is gone"));
            };
            let Some(e) = g.edges.iter().find(|e| {
                e.to == owner
                    && g.nodes[e.from].name == *name
                    && g.nodes[e.from]
                        .instance
                        .as_ref()
                        .is_some_and(|i| i.owner == owner)
            }) else {
                break;
            };
            let src = crate::ports::source(&g.nodes, e.from, e.out);
            let new = match crate::actions::remove_wire(&g.nodes, e) {
                crate::actions::Wire::Disconnect { node, input }
                | crate::actions::Wire::UnplugRow {
                    to: node, input, ..
                } => {
                    let row = crate::args::row(&g.nodes[node], input).ok_or("no such input")?;
                    // A whole `uv` argument is a vec2 whatever the
                    // parameter takes (`length(uv)`).
                    let ty = IMPLICIT.iter().find(|(n, _)| n == name).map(|(_, t)| *t);
                    crate::args::disconnect_row(&out, &compiled, *stmt, &row, &src, ty, None)?.0
                }
                _ => crate::refactor::unplug(&out, &compiled, *stmt, name, None)?.text,
            };
            if new == out {
                return Err(format!("can't disconnect {name}"));
            }
            out = new;
        }
        let file = parse(&out).file;
        out = placement::set_attr(&out, &file, *stmt, name, None);
    }
    Ok(out)
}

/// A short label for `changes`, for the status line and undo history.
pub fn label(changes: &[Change], file: &File) -> String {
    let owner = |o: &usize| file.stmts.get(*o).map_or("?", |s| s.name.name.as_str());
    match changes {
        [Change::Set { owner: o, name, .. }] => format!("{name} node for {}", owner(o)),
        many => format!("{} input nodes", many.len()),
    }
}

/// Whether input `k` of `n` may take a fresh `uv` / `texel` node (#97): a
/// vec2 row of a node with a statement, not wired yet.
pub fn takes_implicit(n: &Node, k: usize) -> bool {
    takes_value(n, k, "uv")
}

/// Whether input `k` of `n` may take a fresh node of implicit value `name`
/// (#97, #177): a row of its type (vec2 for `uv` and `texel`, float for
/// `pi` and `tau`) of a node with a statement, not wired yet.
pub fn takes_value(n: &Node, k: usize, name: &str) -> bool {
    let ty = crate::graph::implicit_type(name);
    ty.is_some()
        && n.stmt.is_some()
        && n.broken.is_none()
        && crate::args::row(n, k).is_some()
        && n.inputs
            .get(k)
            .is_some_and(|p| p.ty == ty && p.binding != Binding::Wire)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &str = "\
#[pos(200, 0), uv(-160, 0)]
let a = fbm(uv)
#[pos(200, 120)]
let b = worley(uv, freq=4) * 2.0
#[pos(400, 0)]
out o = a + b
";

    fn compile(src: &str) -> isoline_lang::Compiled {
        crate::doc::compile_at(src, 16)
    }

    fn sound(text: &str) {
        let c = compile(text);
        assert!(!c.has_errors(), "{text}\n{:?}", c.diagnostics);
        assert_eq!(
            isoline_lang::fmt::format(text).as_deref(),
            Ok(text),
            "not fmt-stable"
        );
    }

    #[test]
    fn reading_instances() {
        sound(SRC);
        let f = parse(SRC).file;
        assert_eq!(read(&f.stmts[0]), [("uv", (-160.0, 0.0))]);
        assert!(read(&f.stmts[1]).is_empty());
        // A statement that does not read `uv` has no instance, and a
        // malformed attribute is ignored.
        let f = parse("#[uv(1, 2)]\nlet a = 1.0\n#[uv(x)]\nlet b = uv.x\n").file;
        assert!(read(&f.stmts[0]).is_empty());
        assert!(read(&f.stmts[1]).is_empty());
        // Block inputs count; a block body does not.
        let f = parse("#[uv(-1, 0)]\nblock m(p = uv) -> v {\n    p.x\n}\n#[uv(-1, 0)]\nblock n(k = 1.0) -> v {\n    uv.x * k\n}\n").file;
        assert_eq!(read(&f.stmts[0]).len(), 1);
        assert!(read(&f.stmts[1]).is_empty());
    }

    /// The uv nodes of `g`, with their owners' names.
    fn uvs(g: &Graph) -> Vec<(&str, &Instance)> {
        g.nodes
            .iter()
            .filter(|n| n.name == "uv" && n.kind.is_none())
            .map(|n| {
                let inst = n.instance.as_ref().expect("every uv node is an instance");
                (g.nodes[inst.owner].name.as_str(), inst)
            })
            .collect()
    }

    fn target_of(g: &Graph, owner: &str) -> (usize, String) {
        let i = g
            .nodes
            .iter()
            .position(|n| {
                n.instance
                    .as_ref()
                    .is_some_and(|i| g.nodes[i.owner].name == owner)
            })
            .unwrap();
        target(g, i).unwrap()
    }

    /// #108: deleting a uv node deletes it: an argument whose default is
    /// `uv` is dropped (and the row shows its default with no node), and
    /// the attribute goes.
    #[test]
    fn delete_drops_a_uv_default_argument() {
        let g = crate::graph::build(SRC, &compile(SRC));
        let t = delete(SRC, &[target_of(&g, "a")]).unwrap();
        assert!(t.starts_with("#[pos(200, 0)]\nlet a = fbm()\n"), "{t}");
        sound(&t);
        let g = crate::graph::build(&t, &compile(&t));
        assert_eq!(uvs(&g).iter().map(|(o, _)| *o).collect::<Vec<_>>(), ["b"]);
        let a = g.nodes.iter().find(|n| n.name == "a").unwrap();
        assert!(matches!(&a.inputs[0].binding, crate::graph::Binding::Default(d) if d == "uv"));
        // A positional argument after it is kept by name.
        let src = "let n = fbm(uv, 4)\nout o = n\n";
        let g = crate::graph::build(src, &compile(src));
        let t = delete(src, &[target_of(&g, "n")]).unwrap();
        assert_eq!(t, "let n = fbm(freq=4)\nout o = n\n");
        sound(&t);
    }

    /// An argument with no `uv` default becomes a typed placeholder, and so
    /// does an expression operand; every reference goes.
    #[test]
    fn delete_replaces_other_references() {
        let src = "let l = length(uv)\nlet e = uv * 4.0 + uv.yx\nout o = l + e.x\n";
        let g = crate::graph::build(src, &compile(src));
        let t = delete(src, &[target_of(&g, "l")]).unwrap();
        assert!(t.starts_with("let l = length(vec2(0.0, 0.0))\n"), "{t}");
        sound(&t);
        let t = delete(src, &[target_of(&g, "e")]).unwrap();
        assert!(
            t.contains("let e = vec2(0.0, 0.0) * 4.0 + vec2(0.0, 0.0).yx\n"),
            "{t}"
        );
        sound(&t);
        let g = crate::graph::build(&t, &compile(&t));
        assert_eq!(uvs(&g).iter().map(|(o, _)| *o).collect::<Vec<_>>(), ["l"]);
    }

    /// Box delete: several at once, one text; one undo step restores both
    /// the attributes and the arguments.
    #[test]
    fn box_delete_and_undo() {
        let g = crate::graph::build(SRC, &compile(SRC));
        let t = delete(SRC, &[target_of(&g, "a"), target_of(&g, "b")]).unwrap();
        assert_eq!(
            t,
            // `b` is an expression: its `uv` becomes a placeholder.
            "#[pos(200, 0)]\nlet a = fbm()\n#[pos(200, 120)]\nlet b = worley(vec2(0.0, 0.0), freq=4) * 2.0\n#[pos(400, 0)]\nout o = a + b\n"
        );
        sound(&t);
        assert!(uvs(&crate::graph::build(&t, &compile(&t))).is_empty());
        let mut h = crate::history::History::with_cap(16);
        let snap = |text: &str| crate::history::Snapshot {
            text: text.into(),
            cursor: 0,
        };
        h.record(snap(SRC), Some("deleted 2 input nodes".into()));
        assert_eq!(h.undo(snap(&t)).unwrap().state.text, SRC);
        assert!(!h.can_undo());
    }

    /// #169: a new reader joins a uv node by an offset that lands exactly
    /// on that node's corner, whatever the grid.
    #[test]
    fn share_lands_on_the_given_corner() {
        let src = "#[pos(200, 0), uv(-160, 0)]
let a = fbm(uv)
#[pos(305, 247)]
let n = worley(uv)
out o = a + n
";
        let t = share(src, "n", "uv", (40, 0));
        assert!(
            t.contains(
                "#[pos(305, 247), uv(-265, -247)]
let n"
            ),
            "{t}"
        );
        sound(&t);
        // Again: the attribute is replaced, not added.
        assert_eq!(share(&t, "n", "uv", (40, 0)), t);
        // Not a reader, no position, no such item: unchanged.
        assert_eq!(share(src, "n", "texel", (0, 0)), src);
        let bare = "let n = worley(uv)
out o = n
";
        assert_eq!(share(bare, "n", "uv", (0, 0)), bare);
        assert_eq!(share(src, "zz", "uv", (0, 0)), src);
    }

    #[test]
    fn new_nodes_get_their_own_uv() {
        let src = "#[pos(0, 0)]\nlet k = 2.0\n#[pos(200, 0)]\nlet fbm1 = fbm(uv, freq=k)\n#[pos(200, 120)]\nlet e = k * 2.0\n";
        let f = parse(src).file;
        let c = give_new(&f, src, "fbm1");
        assert_eq!(
            c,
            [Change::Set {
                owner: 1,
                name: "uv".into(),
                at: NEW_OFFSET
            }]
        );
        let t = apply(src, &c);
        assert!(t.contains("#[pos(200, 0), uv(-160, 0)]\nlet fbm1"), "{t}");
        sound(&t);
        // Nothing for a node that reads no implicit value, or one already
        // given an instance.
        assert!(give_new(&f, src, "e").is_empty());
        assert!(give_new(&parse(&t).file, &t, "fbm1").is_empty());
        assert_eq!(with_own(src, "fbm1"), t);
        // Without `#[pos]`, the attribute goes on its own line.
        let t = apply(
            "let n = uv.x\n",
            &give_new(&parse("let n = uv.x\n").file, "let n = uv.x\n", "n"),
        );
        assert_eq!(t, "#[uv(-160, 0)]\nlet n = uv.x\n");
    }

    /// #177: a `pi` node is wired into a float row only, as `pi`, and
    /// saved like a `uv` one; deleting it gives the row back its value.
    #[test]
    fn constant_nodes_wire_into_float_rows() {
        let src = "#[pos(200, 0)]\nlet r = rotate(uv * 2.0, 0.5)\nout o = r.x\n";
        let c = compile(src);
        let g = crate::graph::build(src, &c);
        let r = g.nodes.iter().position(|n| n.name == "r").unwrap();
        // `p` is a vec2 row: `uv`, not `pi`; `angle` a float row: `pi`.
        assert!(takes_value(&g.nodes[r], 0, "uv") && !takes_value(&g.nodes[r], 0, "pi"));
        assert!(takes_value(&g.nodes[r], 1, "tau") && !takes_value(&g.nodes[r], 1, "texel"));
        assert!(!takes_value(&g.nodes[r], 1, "e"));
        let row = crate::args::row(&g.nodes[r], 1).unwrap();
        let t = connect_new(src, &c, "pi", 0, &row, g.nodes[r].inputs[1].ty).unwrap();
        let t = apply(&t, &give_new(&parse(&t).file, &t, "r"));
        assert_eq!(
            t,
            "#[pos(200, 0), uv(-160, 0), pi(-160, 60)]\nlet r = rotate(uv * 2.0, pi)\nout o = r.x\n"
        );
        sound(&t);
        // `#[pi(…)]` is a known attribute: no warning either.
        assert!(compile(&t).diagnostics.is_empty(), "{t}");
        let g = crate::graph::build(&t, &compile(&t));
        let pi = g.nodes.iter().position(|n| n.name == "pi").unwrap();
        assert_eq!(
            g.nodes[pi].instance.as_ref().unwrap().offset,
            Offset { x: -160.0, y: 60.0 }
        );
        let d = delete(&t, &[target(&g, pi).unwrap()]).unwrap();
        assert!(d.contains("let r = rotate(uv * 2.0, 0.0)\n"), "{d}");
        assert!(!d.contains("pi("), "{d}");
        sound(&d);
    }
}
