//! Instance nodes on the canvas (#94, #97): where an implicit input's own
//! node is drawn, and the change a move of it writes. The text edits are
//! [`isoline_edit::instances`].

use egui::{Pos2, Rect, Vec2};

use crate::graph::{Graph, Node};
use crate::placement;

pub use isoline_edit::instances::*;

/// `(dx, dy)` snapped to the grid.
fn snapped(v: Vec2) -> (i64, i64) {
    (placement::snap(v.x), placement::snap(v.y))
}

/// The instance offset that puts an instance's corner at `at` for an owner
/// whose corner is at `owner`, on the grid.
pub fn offset(at: Pos2, owner: Pos2) -> (i64, i64) {
    snapped(at - owner)
}

/// An instance moved so its corner is at `at` while its owner's is at
/// `owner`: the change to write, unless its offset is unchanged.
pub fn moved(g: &Graph, i: usize, at: Pos2, owner: Pos2) -> Option<Change> {
    let n = &g.nodes[i];
    let inst = n.instance.as_ref()?;
    let new = offset(at, owner);
    (new != snapped(Vec2::new(inst.offset.x, inst.offset.y))).then(|| Change::Set {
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
            rects[i] = Rect::from_min_size(
                o.min + Vec2::new(inst.offset.x, inst.offset.y),
                rects[i].size(),
            );
        }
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

    /// #108: every uv node belongs to one consumer; one without
    /// `#[uv(...)]` is drawn at the default offset and nothing is written.
    #[test]
    fn instances_are_nodes_of_their_own() {
        let c = compile(SRC);
        let g = crate::graph::build(SRC, &c);
        let u = uvs(&g);
        assert_eq!(u.len(), 2);
        let (a, ia) = u.iter().find(|(o, _)| *o == "a").unwrap();
        assert_eq!(
            (*a, ia.offset, ia.auto),
            ("a", Offset { x: -160.0, y: 0.0 }, false)
        );
        let (_, ib) = u.iter().find(|(o, _)| *o == "b").unwrap();
        assert_eq!((ib.offset, ib.auto), (Offset { x: -160.0, y: 0.0 }, true));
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
        assert_eq!(
            own.instance.as_ref().unwrap().offset,
            Offset { x: -200.0, y: 40.0 }
        );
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
}
