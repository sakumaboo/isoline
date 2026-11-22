//! Instances of implicit inputs (#94, #108, docs/DESIGN.md §14.3): every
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
//! - **Moving** an instance rewrites its offset; moving its consumer moves it
//!   along.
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
//!   ([`crate::canvas::adopt`]), as one edit. From a vec2 input's `+` or
//!   dropped wire, the palette wires a fresh one in ([`connect_new`]).
//!
//! Every edit is a [`Change`]; [`apply`] makes a list of them one text edit,
//! so the app records one undo step per action.

use egui::{Pos2, Rect, Vec2};
use isoline_lang::ast::{AttrArg, ExprKind, File, Stmt, StmtKind};
use isoline_lang::parser::parse;

use crate::graph::{Graph, IMPLICIT, Node};
use crate::placement;

/// Where a new node's own `uv` goes, from the node's top-left corner: one
/// minimum node width (96) and a gap to its left, on the grid.
pub const NEW_OFFSET: (i64, i64) = (-160, 0);

/// The subtitle of a transient `uv` / `texel` node (#97).
pub const TRANSIENT_HINT: &str = "wire me — not saved until connected";

/// How far below a duplicated `uv` node its copy goes.
pub const DUPLICATE_STEP: f32 = 60.0;

/// An instance node's owner: the consumer it feeds, and where it sits.
#[derive(Clone, Debug, PartialEq)]
pub struct Instance {
    /// The consumer's node index.
    pub owner: usize,
    /// The consumer's name and keyword, for the instance's node key.
    pub owner_name: String,
    pub owner_kind: &'static str,
    /// From the consumer's top-left corner to the instance's, canvas units.
    pub offset: Vec2,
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
/// at [`NEW_OFFSET`].
pub fn give_new(file: &File, name: &str) -> Vec<Change> {
    let Some(owner) = file
        .stmts
        .iter()
        .rposition(|s| s.name.name == name && !matches!(s.kind, StmtKind::Set | StmtKind::Fn))
    else {
        return Vec::new();
    };
    let s = &file.stmts[owner];
    IMPLICIT
        .iter()
        .filter(|(n, _)| reads(s, n) && !s.attrs.iter().any(|a| a.name.name == *n))
        .map(|(n, _)| Change::Set {
            owner,
            name: n.to_string(),
            at: NEW_OFFSET,
        })
        .collect()
}

/// `text` (just changed to insert the statement `name`) with [`give_new`]'s
/// instances. The attributes go above the statement, so a byte range inside
/// it moves by the growth in length.
pub fn with_own(text: &str, name: &str) -> String {
    apply(text, &give_new(&parse(text).file, name))
}

/// `(dx, dy)` snapped to the grid.
fn snapped(v: Vec2) -> (i64, i64) {
    (placement::snap(v.x), placement::snap(v.y))
}

/// The instance offset that puts an instance's corner at `at` for an owner
/// whose corner is at `owner`, on the grid.
pub fn offset(at: Pos2, owner: Pos2) -> (i64, i64) {
    snapped(at - owner)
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
            let new = match crate::canvas::remove_wire(&g.nodes, e) {
                crate::canvas::Wire::Disconnect { node, input }
                | crate::canvas::Wire::UnplugRow {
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

/// An instance moved so its corner is at `at` while its owner's is at
/// `owner`: the change to write, unless its offset is unchanged.
pub fn moved(g: &Graph, i: usize, at: Pos2, owner: Pos2) -> Option<Change> {
    let n = &g.nodes[i];
    let inst = n.instance.as_ref()?;
    let new = offset(at, owner);
    (new != snapped(inst.offset)).then(|| Change::Set {
        owner: g.nodes[inst.owner].stmt.unwrap_or_default(),
        name: n.name.clone(),
        at: new,
    })
}

/// Instance nodes follow their owners: each one's rectangle is its owner's
/// corner plus its offset.
pub fn follow(nodes: &[Node], rects: &mut [Rect]) {
    for (i, n) in nodes.iter().enumerate() {
        if let Some(inst) = &n.instance
            && let Some(o) = rects.get(inst.owner).copied()
        {
            rects[i] = Rect::from_min_size(o.min + inst.offset, rects[i].size());
        }
    }
}

/// A short label for `changes`, for the status line and undo history.
pub fn label(changes: &[Change], file: &File) -> String {
    let owner = |o: &usize| file.stmts.get(*o).map_or("?", |s| s.name.name.as_str());
    match changes {
        [Change::Set { owner: o, name, .. }] => format!("{name} node for {}", owner(o)),
        many => format!("{} input nodes", many.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::vec2;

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

    /// #108: every uv node belongs to one consumer; one without
    /// `#[uv(...)]` is drawn at the default offset and nothing is written.
    #[test]
    fn instances_are_nodes_of_their_own() {
        let c = compile(SRC);
        let g = crate::graph::build(SRC, &c);
        let u = uvs(&g);
        assert_eq!(u.len(), 2);
        let (a, ia) = u.iter().find(|(o, _)| *o == "a").unwrap();
        assert_eq!((*a, ia.offset, ia.auto), ("a", vec2(-160.0, 0.0), false));
        let (_, ib) = u.iter().find(|(o, _)| *o == "b").unwrap();
        assert_eq!((ib.offset, ib.auto), (vec2(-160.0, 0.0), true));
        // Each consumer reads its own.
        for to in ["a", "b"] {
            let t = g.nodes.iter().position(|n| n.name == to).unwrap();
            let e = g.edges.iter().find(|e| e.to == t).unwrap();
            assert_eq!(g.nodes[e.from].instance.as_ref().unwrap().owner, t);
        }
        // Distinct node keys, so each is selected and placed by itself.
        let keys: Vec<_> = g
            .nodes
            .iter()
            .filter(|n| n.name == "uv")
            .map(crate::canvas::key)
            .collect();
        assert_ne!(keys[0], keys[1]);
        // Instances follow their owner.
        let mut rects: Vec<Rect> = g
            .nodes
            .iter()
            .map(|_| Rect::from_min_size(Pos2::ZERO, vec2(96.0, 32.0)))
            .collect();
        let owner = g.nodes.iter().position(|n| n.name == "a").unwrap();
        rects[owner] = Rect::from_min_size(Pos2::new(200.0, 0.0), vec2(96.0, 32.0));
        follow(&g.nodes, &mut rects);
        let i = g
            .nodes
            .iter()
            .position(|n| n.instance.as_ref().is_some_and(|i| i.owner == owner))
            .unwrap();
        assert_eq!(rects[i].min, Pos2::new(40.0, 0.0));
        // An old file without attributes: one auto instance per reader,
        // however often it reads `uv`.
        let old = "let a = fbm(uv)\nlet b = worley(uv, freq=4) * 2.0 + uv.x\nlet c = 0.5\nout o = a + b + c\n";
        let g = crate::graph::build(old, &compile(old));
        let u = uvs(&g);
        assert_eq!(
            u.iter().map(|(o, i)| (*o, i.auto)).collect::<Vec<_>>(),
            [("a", true), ("b", true)]
        );
        // Moving an auto instance writes its attribute; leaving it at the
        // default offset writes nothing.
        let ib = g
            .nodes
            .iter()
            .position(|n| {
                n.instance
                    .as_ref()
                    .is_some_and(|i| g.nodes[i.owner].name == "b")
            })
            .unwrap();
        assert_eq!(
            moved(&g, ib, Pos2::new(40.0, 0.0), Pos2::new(200.0, 0.0)),
            None
        );
        let m = moved(&g, ib, Pos2::new(40.0, 40.0), Pos2::new(200.0, 0.0)).unwrap();
        let t = apply(old, &[m]);
        assert!(t.contains("#[uv(-160, 40)]\nlet b"), "{t}");
    }

    #[test]
    fn moving_an_instance() {
        let c = compile(SRC);
        let g = crate::graph::build(SRC, &c);
        let own = g
            .nodes
            .iter()
            .position(|n| n.instance.as_ref().is_some_and(|i| !i.auto))
            .unwrap();
        let m = moved(&g, own, Pos2::new(60.0, 40.0), Pos2::new(200.0, 0.0)).unwrap();
        let t = apply(SRC, &[m]);
        assert!(t.contains("#[pos(200, 0), uv(-140, 40)]\nlet a"), "{t}");
        sound(&t);
        assert_eq!(
            moved(&g, own, Pos2::new(40.0, 0.0), Pos2::new(200.0, 0.0)),
            None
        );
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

    /// #97: a `uv` placed from the palette is a transient node; wiring it
    /// writes `uv` into the input and saves it as `#[uv(dx, dy)]` on the
    /// consumer, where it stands, as one undo step.
    #[test]
    fn transient_nodes_are_saved_once_wired() {
        let src = "#[pos(200, 0)]
let a = fbm(vec2(0.5, 0.5))
#[pos(400, 0)]
out o = a
";
        sound(src);
        let c = compile(src);
        let mut g = crate::graph::build(src, &c);
        let before = g.nodes.len();
        // Placing it: a node with no text and no wire, keyed apart from
        // every instance.
        let mut canvas = crate::canvas::Canvas::default();
        let id = canvas.add_transient("uv", Pos2::new(0.0, 40.0));
        g.set_transients(canvas.transients());
        assert_eq!(g.nodes.len(), before + 1);
        let t = before;
        let n = &g.nodes[t];
        assert_eq!((n.name.as_str(), n.transient), ("uv", Some(id)));
        assert!(n.stmt.is_none() && n.kind.is_none() && n.instance.is_none());
        assert!(g.edges.iter().all(|e| e.from != t && e.to != t));
        assert_eq!(
            crate::canvas::key(n),
            crate::canvas::transient_key("uv", id)
        );
        // Rebuilt from the text alone, it is gone: unwired, it is not saved.
        assert_eq!(crate::graph::build(src, &c).nodes.len(), before);
        // Wiring it into `a`'s first argument.
        let a = g.nodes.iter().position(|n| n.name == "a").unwrap();
        let mut rects = vec![Rect::from_min_size(Pos2::ZERO, vec2(96.0, 32.0)); g.nodes.len()];
        rects[a] = Rect::from_min_size(Pos2::new(200.0, 0.0), vec2(96.0, 32.0));
        rects[t] = Rect::from_min_size(Pos2::new(0.0, 40.0), vec2(96.0, 32.0));
        let adopt = crate::canvas::adopt(&g.nodes, &rects, t, a).unwrap();
        assert_eq!(adopt.transient, Some(id));
        assert_eq!(
            adopt.change,
            Change::Set {
                owner: 0,
                name: "uv".into(),
                at: (-200, 40)
            }
        );
        // A wire from a node that is not transient adopts nothing.
        assert!(crate::canvas::adopt(&g.nodes, &rects, a, a).is_none());
        let row = crate::args::row(&g.nodes[a], 0).unwrap();
        let types = (Some(isoline_core::Type::Vec2), g.nodes[a].inputs[0].ty);
        let src_t = crate::ports::source(&g.nodes, t, 0);
        let wired = crate::args::try_connect_row(src, &c, &src_t, 0, &row, types).unwrap();
        let text = apply(&wired.text, std::slice::from_ref(&adopt.change));
        assert_eq!(
            text,
            "#[pos(200, 0), uv(-200, 40)]
let a = fbm(uv)
#[pos(400, 0)]
out o = a
"
        );
        sound(&text);
        // From the palette opened on that input: the same text.
        let fresh = connect_new(src, &c, "uv", 0, &row, g.nodes[a].inputs[0].ty).unwrap();
        assert_eq!(apply(&fresh, std::slice::from_ref(&adopt.change)), text);
        // Saved: `a` has its own uv node there, and the transient one is
        // dropped.
        canvas.remove_transient(id);
        assert!(canvas.transients().is_empty());
        let g2 = crate::graph::build(&text, &compile(&text));
        let own = g2.nodes.iter().find(|n| n.instance.is_some()).unwrap();
        assert_eq!(own.instance.as_ref().unwrap().offset, vec2(-200.0, 40.0));
        assert_eq!(g2.nodes.iter().filter(|n| n.name == "uv").count(), 1);
        // One undo step brings the text back.
        let mut h = crate::history::History::with_cap(16);
        let snap = |text: &str| crate::history::Snapshot {
            text: text.into(),
            cursor: 0,
        };
        h.record(snap(src), Some("connected uv → a.p".into()));
        let back = h.undo(snap(&text)).unwrap();
        assert_eq!(back.state.text, src);
        assert!(!h.can_undo());
        // A float input takes none.
        let bad = "#[pos(200, 0)]
let b = invert(0.5)
";
        let cb = compile(bad);
        let gb = crate::graph::build(bad, &cb);
        let b = gb.nodes.iter().position(|n| n.name == "b").unwrap();
        assert!(!crate::canvas::takes_implicit(&gb.nodes[b], 0));
        assert!(crate::canvas::takes_implicit(&g.nodes[a], 0));
    }

    #[test]
    fn new_nodes_get_their_own_uv() {
        let src = "#[pos(0, 0)]\nlet k = 2.0\n#[pos(200, 0)]\nlet fbm1 = fbm(uv, freq=k)\n#[pos(200, 120)]\nlet e = k * 2.0\n";
        let f = parse(src).file;
        let c = give_new(&f, "fbm1");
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
        assert!(give_new(&f, "e").is_empty());
        assert!(give_new(&parse(&t).file, "fbm1").is_empty());
        assert_eq!(with_own(src, "fbm1"), t);
        // Without `#[pos]`, the attribute goes on its own line.
        let t = apply(
            "let n = uv.x\n",
            &give_new(&parse("let n = uv.x\n").file, "n"),
        );
        assert_eq!(t, "#[uv(-160, 0)]\nlet n = uv.x\n");
    }
}
