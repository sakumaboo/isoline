//! Instances of implicit inputs (#94, docs/DESIGN.md §14.3): an implicit
//! value such as `uv` can be drawn as several nodes. The text stays plain
//! `uv`; which node feeds a statement is layout, stored on the consumer as
//! `#[uv(dx, dy)]` (`#[texel(dx, dy)]` for `texel`): the consumer has its own
//! `uv` node, with its top-left corner at `(dx, dy)` from the consumer's.
//! Consumers without the attribute read the shared `uv` node.
//!
//! - **New nodes** that read `uv` get their own instance just left of them
//!   ([`give_new`], [`NEW_OFFSET`]).
//! - **Duplicating** a `uv` node gives the nearest reader of the shared node
//!   its own instance, just below the duplicated node ([`duplicate`]).
//! - **Moving** an instance rewrites its offset; moving its consumer moves it
//!   along.
//! - **Deleting** an instance removes the attribute; the consumer's wire falls
//!   back to the shared node ([`delete`]).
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

use egui::{Pos2, Rect, Vec2, vec2};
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
}

/// An edit of the instance attributes of statement `owner`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// Give `owner` its own `name` node at `at` from its corner.
    Set {
        owner: usize,
        name: String,
        at: (i64, i64),
    },
    /// Take it away: `owner` reads the shared node again.
    Remove { owner: usize, name: String },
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
            Change::Remove { owner, name } => placement::set_attr(&out, &file, *owner, name, None),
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

/// Ctrl+D (or the menu's duplicate) on implicit node `i`: the reader of the
/// shared node of the same value nearest to `i` (by node corners in `rects`)
/// that has no instance of it gets one, just below `i`. Refused when every
/// reader already has its own.
pub fn duplicate(g: &Graph, rects: &[Rect], i: usize) -> Result<Change, String> {
    let n = &g.nodes[i];
    let name = n.name.clone();
    let every = format!("every reader of {name} has its own {name} node");
    let shared = shared_node(g, &name).ok_or(every.clone())?;
    let at = rects[i].min + vec2(0.0, DUPLICATE_STEP);
    let owner = g
        .edges
        .iter()
        .filter(|e| e.from == shared)
        .map(|e| e.to)
        .filter(|&t| g.nodes[t].stmt.is_some() && g.nodes[t].broken.is_none())
        .min_by(|&a, &b| {
            let d = |t: usize| rects[t].min.distance(rects[i].min);
            d(a).total_cmp(&d(b))
        })
        .ok_or(every)?;
    Ok(Change::Set {
        owner: g.nodes[owner].stmt.unwrap_or_default(),
        name,
        at: offset(at, rects[owner].min),
    })
}

/// The shared node of implicit value `name`, if it is drawn.
fn shared_node(g: &Graph, name: &str) -> Option<usize> {
    g.nodes.iter().position(|n| {
        n.kind.is_none() && n.broken.is_none() && n.instance.is_none() && n.name == name
    })
}

/// Del (or the menu's delete) on implicit node `i`: an instance's attribute
/// is removed. The shared node can't be deleted (it disappears by itself
/// when nothing reads it).
pub fn delete(g: &Graph, i: usize) -> Result<Change, String> {
    let n = &g.nodes[i];
    let inst = n
        .instance
        .as_ref()
        .ok_or(format!("the shared {} node can't be deleted", n.name))?;
    let owner = g.nodes[inst.owner].stmt.ok_or("no owner")?;
    Ok(Change::Remove {
        owner,
        name: n.name.clone(),
    })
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
        [Change::Remove { owner: o, name }] => format!("removed {}'s {name} node", owner(o)),
        many => format!("{} input nodes", many.len()),
    }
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

    #[test]
    fn instances_are_nodes_of_their_own() {
        let c = compile(SRC);
        let g = crate::graph::build(SRC, &c);
        let uvs: Vec<&Node> = g.nodes.iter().filter(|n| n.name == "uv").collect();
        assert_eq!(uvs.len(), 2);
        let own = uvs.iter().find(|n| n.instance.is_some()).unwrap();
        let inst = own.instance.as_ref().unwrap();
        assert_eq!(g.nodes[inst.owner].name, "a");
        assert_eq!(inst.offset, vec2(-160.0, 0.0));
        // `a` reads its own uv, `b` the shared one.
        let from = |to: &str| {
            let t = g.nodes.iter().position(|n| n.name == to).unwrap();
            let e = g.edges.iter().find(|e| e.to == t).unwrap();
            &g.nodes[e.from]
        };
        assert!(from("a").instance.is_some());
        assert!(from("b").instance.is_none() && from("b").name == "uv");
        // Distinct node keys, so each is selected and placed by itself.
        let keys: Vec<_> = uvs.iter().map(|n| crate::canvas::key(n)).collect();
        assert_ne!(keys[0], keys[1]);
        // Instances follow their owner.
        let mut rects: Vec<Rect> = g
            .nodes
            .iter()
            .map(|_| Rect::from_min_size(Pos2::ZERO, vec2(96.0, 32.0)))
            .collect();
        rects[inst.owner] = Rect::from_min_size(Pos2::new(200.0, 0.0), vec2(96.0, 32.0));
        follow(&g.nodes, &mut rects);
        let i = g.nodes.iter().position(|n| n.instance.is_some()).unwrap();
        assert_eq!(rects[i].min, Pos2::new(40.0, 0.0));
        // Without instances the shared node is the only one: old files look
        // the same.
        let plain = SRC.replace(", uv(-160, 0)", "");
        let g = crate::graph::build(&plain, &compile(&plain));
        assert_eq!(g.nodes.iter().filter(|n| n.name == "uv").count(), 1);
        assert!(g.nodes.iter().all(|n| n.instance.is_none()));
    }

    #[test]
    fn duplicate_move_and_delete() {
        let c = compile(SRC);
        let g = crate::graph::build(SRC, &c);
        let rects: Vec<Rect> = g
            .nodes
            .iter()
            .map(|n| {
                let at = match n.name.as_str() {
                    "a" => Pos2::new(200.0, 0.0),
                    "b" => Pos2::new(200.0, 120.0),
                    _ => Pos2::new(0.0, 100.0),
                };
                Rect::from_min_size(at, vec2(96.0, 32.0))
            })
            .collect();
        let shared = g
            .nodes
            .iter()
            .position(|n| n.name == "uv" && n.instance.is_none())
            .unwrap();
        let own = g.nodes.iter().position(|n| n.instance.is_some()).unwrap();
        // Duplicating gives `b`, the shared node's only reader, an instance
        // under the duplicated node.
        let d = duplicate(&g, &rects, shared).unwrap();
        assert_eq!(
            d,
            Change::Set {
                owner: 1,
                name: "uv".into(),
                at: (-200, 40)
            }
        );
        let t = apply(SRC, &[d]);
        assert!(t.contains("#[pos(200, 120), uv(-200, 40)]\nlet b"), "{t}");
        sound(&t);
        // Now every reader has its own: duplicating again is refused.
        let g2 = crate::graph::build(&t, &compile(&t));
        assert_eq!(g2.nodes.iter().filter(|n| n.name == "uv").count(), 2);
        let i = g2.nodes.iter().position(|n| n.name == "uv").unwrap();
        let rects2 = vec![Rect::from_min_size(Pos2::ZERO, vec2(96.0, 32.0)); g2.nodes.len()];
        assert!(duplicate(&g2, &rects2, i).is_err());
        // Moving an instance rewrites its offset; not moving it writes
        // nothing.
        let m = moved(&g, own, Pos2::new(60.0, 40.0), Pos2::new(200.0, 0.0)).unwrap();
        let t = apply(SRC, &[m]);
        assert!(t.contains("#[pos(200, 0), uv(-140, 40)]\nlet a"), "{t}");
        sound(&t);
        assert_eq!(
            moved(&g, own, Pos2::new(40.0, 0.0), Pos2::new(200.0, 0.0)),
            None
        );
        // Deleting an instance removes its attribute: `a` reads the shared
        // node again. The shared node can't be deleted.
        let t = apply(SRC, &[delete(&g, own).unwrap()]);
        assert!(t.starts_with("#[pos(200, 0)]\nlet a = fbm(uv)\n"), "{t}");
        sound(&t);
        assert!(delete(&g, shared).is_err());
        // Changes made together are one edit.
        let both = apply(
            SRC,
            &[
                delete(&g, own).unwrap(),
                Change::Set {
                    owner: 1,
                    name: "uv".into(),
                    at: (-160, 0),
                },
            ],
        );
        assert!(both.contains("#[pos(200, 0)]\nlet a") && both.contains("uv(-160, 0)]\nlet b"));
        sound(&both);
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
        // the shared node.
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
