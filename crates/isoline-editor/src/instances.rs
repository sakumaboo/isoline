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

/// A canvas point rounded to whole units, to compare corners.
fn spot(p: Pos2) -> (i64, i64) {
    (p.x.round() as i64, p.y.round() as i64)
}

/// Shared `uv` / `texel` nodes (#169, #170): instances of the same value
/// whose corners land on the same spot are one node with several readers.
/// For each node, the first instance of its group (itself when it shares
/// with none, and for every node that is not an instance).
pub fn shared(nodes: &[Node], rects: &[Rect]) -> Vec<usize> {
    let mut first: std::collections::HashMap<(&str, (i64, i64)), usize> =
        std::collections::HashMap::new();
    (0..nodes.len())
        .map(|i| match (&nodes[i].instance, rects.get(i)) {
            (Some(_), Some(r)) => *first
                .entry((nodes[i].name.as_str(), spot(r.min)))
                .or_insert(i),
            _ => i,
        })
        .collect()
}

/// The nodes of node `i`'s group in [`shared`]'s `first`: `i` alone unless
/// it is a shared instance.
pub fn group(first: &[usize], i: usize) -> Vec<usize> {
    let f = first.get(i).copied().unwrap_or(i);
    (0..first.len()).filter(|&j| first[j] == f).collect()
}

/// The exact offset (whole units, not snapped) that puts an instance's
/// corner at `at` for an owner whose corner is at `owner`: a reader that
/// joins a shared node lands exactly on it, wherever it is.
pub fn offset_to(at: Pos2, owner: Pos2) -> (i64, i64) {
    let (a, o) = (spot(at), spot(owner));
    (a.0 - o.0, a.1 - o.1)
}

/// An instance whose corner is at `at` while its owner's is at `owner`:
/// moved itself, or left in place while its owner moved (#170). The change
/// to write, unless its offset is unchanged. The offset is exact, so the
/// instances of a shared node (#169) moved to one snapped spot all land
/// there, whatever their owners' corners.
pub fn moved(g: &Graph, i: usize, at: Pos2, owner: Pos2) -> Option<Change> {
    let n = &g.nodes[i];
    let inst = n.instance.as_ref()?;
    let new = offset_to(at, owner);
    let old = (inst.offset.x.round() as i64, inst.offset.y.round() as i64);
    (new != old).then(|| Change::Set {
        owner: g.nodes[inst.owner].stmt.unwrap_or_default(),
        name: n.name.clone(),
        at: new,
    })
}

/// For duplicating `items` (statement, corner for one without a `#[pos]`):
/// each copy, by its index in `items`, that shares its original's `uv` /
/// `texel` node, with the value's name and that node's corner on the canvas
/// (#169). A node that is `selected` itself is duplicated along with its
/// reader, so that copy keeps its own.
pub fn copy_shares(
    g: &Graph,
    file: &isoline_lang::ast::File,
    items: &[(usize, Option<(i64, i64)>)],
    selected: &std::collections::HashSet<crate::canvas::NodeKey>,
) -> Vec<(usize, String, (i64, i64))> {
    let mut out = Vec::new();
    for (k, &(s, at)) in items.iter().enumerate() {
        let origin = file
            .stmts
            .get(s)
            .and_then(placement::read_pos)
            .map(|(x, y)| (x.round() as i64, y.round() as i64))
            .or(at);
        let Some((x, y)) = origin else {
            continue;
        };
        for n in &g.nodes {
            let Some(inst) = &n.instance else {
                continue;
            };
            if g.nodes.get(inst.owner).and_then(|o| o.stmt) != Some(s)
                || selected.contains(&crate::canvas::key(n))
            {
                continue;
            }
            let at = (
                x + inst.offset.x.round() as i64,
                y + inst.offset.y.round() as i64,
            );
            out.push((k, n.name.clone(), at));
        }
    }
    out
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

    /// Canvas rectangles of `text`'s graph, as the canvas lays it out.
    fn laid_out(text: &str) -> (Graph, Vec<Rect>) {
        let g = crate::graph::build(text, &compile(text));
        let pins = crate::canvas::pins(&isoline_lang::parser::parse(text).file);
        let mut positions = std::collections::HashMap::new();
        let rects = crate::canvas::layout_with(&g.nodes, &pins, &mut positions, 8.0, &|_| false);
        (g, rects)
    }

    /// The uv node of reader `owner`.
    fn uv_of(g: &Graph, owner: &str) -> usize {
        g.nodes
            .iter()
            .position(|n| {
                n.instance
                    .as_ref()
                    .is_some_and(|i| g.nodes[i.owner].name == owner)
            })
            .unwrap_or_else(|| panic!("no uv for {owner}"))
    }

    /// #169: a node added from a uv node's output (the `+`, a wire dropped
    /// on empty canvas, a quick expression) shares that uv node: no second
    /// one appears.
    #[test]
    fn a_node_added_from_a_uv_node_shares_it() {
        let (g, rects) = laid_out(SRC);
        let ua = uv_of(&g, "a");
        let corner = rects[ua].min;
        assert_eq!(corner, Pos2::new(40.0, 0.0));
        let from = crate::palette::From {
            src: crate::ports::source(&g.nodes, ua, 0),
            ty: g.nodes[ua].outputs[0].ty,
        };
        let file = compile(SRC).file;
        let entry = crate::palette::Entry::Builtin(isoline_lang::builtins::lookup("worley")[0]);
        let r = crate::palette::insert(SRC, &file, entry, (300, 260), Some(&from)).unwrap();
        // As the app adds it: its own uv node, then joined to the one it
        // came from.
        let text = share(&with_own(&r.text, &r.name), &r.name, "uv", (40, 0));
        sound(&text);
        assert!(text.contains("#[pos(300, 260), uv(-260, -260)]"), "{text}");
        let (g2, rects2) = laid_out(&text);
        let (ua2, un) = (uv_of(&g2, "a"), uv_of(&g2, &r.name));
        assert_eq!(rects2[un].min, corner);
        let first = shared(&g2.nodes, &rects2);
        assert_eq!(first[un], first[ua2]);
        // Drawn as one node: the uv groups are a's (shared) and b's.
        let groups: std::collections::HashSet<usize> = (0..g2.nodes.len())
            .filter(|&i| g2.nodes[i].instance.is_some())
            .map(|i| first[i])
            .collect();
        assert_eq!(groups.len(), 2);
        // Without the share it would be a second node.
        let (g3, rects3) = laid_out(&with_own(&r.text, &r.name));
        let first3 = shared(&g3.nodes, &rects3);
        assert_ne!(first3[uv_of(&g3, &r.name)], first3[uv_of(&g3, "a")]);
        // A node that does not read uv, or has no `#[pos]`, is left alone.
        assert_eq!(share(SRC, "o", "uv", (0, 0)), SRC);
    }

    /// #169: a wire dragged from a uv node into an existing node shares
    /// that uv node too.
    #[test]
    fn wiring_a_uv_node_into_another_node_shares_it() {
        let src = "#[pos(200, 0), uv(-160, 0)]
let a = fbm(uv)
#[pos(200, 200)]
let b = worley(vec2(0.5, 0.5))
out o = a + b
";
        let (g, rects) = laid_out(src);
        let ua = uv_of(&g, "a");
        let b = g.nodes.iter().position(|n| n.name == "b").unwrap();
        let adopt = crate::canvas::adopt(&g.nodes, &rects, ua, b).unwrap();
        assert_eq!(adopt.transient, None);
        assert_eq!(
            adopt.change,
            Change::Set {
                owner: 1,
                name: "uv".into(),
                at: (-160, -200)
            }
        );
        // Its own reader takes nothing.
        let a = g.nodes.iter().position(|n| n.name == "a").unwrap();
        assert!(crate::canvas::adopt(&g.nodes, &rects, ua, a).is_none());
        let row = crate::args::row(&g.nodes[b], 0).unwrap();
        let types = (Some(isoline_core::Type::Vec2), g.nodes[b].inputs[0].ty);
        let wired = crate::args::try_connect_row(
            src,
            &compile(src),
            &crate::ports::source(&g.nodes, ua, 0),
            1,
            &row,
            types,
        )
        .unwrap();
        let text = apply(&wired.text, std::slice::from_ref(&adopt.change));
        sound(&text);
        let (g2, rects2) = laid_out(&text);
        let first = shared(&g2.nodes, &rects2);
        assert_eq!(first[uv_of(&g2, "b")], first[uv_of(&g2, "a")]);
    }

    /// #169: a duplicated reader reads the same uv node, unless that node
    /// was selected and duplicated along with it.
    #[test]
    fn a_duplicate_shares_its_originals_uv_node() {
        let (g, rects) = laid_out(SRC);
        let file = compile(SRC).file;
        let a = g.nodes.iter().position(|n| n.name == "a").unwrap();
        let s = g.nodes[a].stmt.unwrap();
        let items = [(s, Some((200, 0)))];
        let none = std::collections::HashSet::new();
        let shares = copy_shares(&g, &file, &items, &none);
        assert_eq!(shares, [(0, "uv".to_string(), (40, 0))]);
        let d = crate::refactor::duplicate(SRC, &file, &items).unwrap();
        let text = share(&d.text, &d.names[0], "uv", shares[0].2);
        sound(&text);
        let (g2, rects2) = laid_out(&text);
        let first = shared(&g2.nodes, &rects2);
        assert_eq!(first[uv_of(&g2, &d.names[0])], first[uv_of(&g2, "a")]);
        assert_eq!(
            rects2[uv_of(&g2, &d.names[0])].min,
            rects[uv_of(&g, "a")].min
        );
        // With its uv node selected too, the copy keeps a uv of its own.
        let picked: std::collections::HashSet<_> =
            [crate::canvas::key(&g.nodes[uv_of(&g, "a")])].into();
        assert!(copy_shares(&g, &file, &items, &picked).is_empty());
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
