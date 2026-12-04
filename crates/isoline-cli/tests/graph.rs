//! `isoline graph` end to end, on temp copies of the examples (#101).
//!
//! Every query and edit is run through the binary. The round-trip tests
//! check that an edit made from the command line gives exactly the text the
//! editor's action gives: the same `isoline-edit` call, on the same graph.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use isoline_edit::actions::{self, Replaced, Wire};
use isoline_edit::graph::{self, Graph};
use isoline_edit::placement::{self, PreviewAttr};
use isoline_edit::{instances, palette, ports, quick, refactor};
use isoline_lang::Compiled;
use serde_json::Value;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// A fresh copy of `examples/NAME` in its own scratch directory.
fn copy(test: &str, name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("isoline-graph-test-{}-{test}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let to = d.join(name);
    std::fs::copy(root().join("examples").join(name), &to).unwrap();
    to
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap()
}

/// `isoline graph ARGS…`: exit code, stdout, stderr.
fn graph(args: &[&str]) -> (i32, String, String) {
    graph_in(args, None)
}

fn graph_in(args: &[&str], stdin: Option<&str>) -> (i32, String, String) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_isoline"));
    c.env("NO_COLOR", "1").arg("graph").args(args);
    c.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    c.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().unwrap();
    if let Some(s) = stdin {
        use std::io::Write;
        child.stdin.take().unwrap().write_all(s.as_bytes()).unwrap();
    }
    let o = child.wait_with_output().unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

fn json(s: &str) -> Value {
    serde_json::from_str(s.trim()).unwrap_or_else(|e| panic!("{e}: {s}"))
}

fn p(f: &Path) -> &str {
    f.to_str().unwrap()
}

/// Run an edit on `f`; it must succeed. Returns the file's new text.
fn edit(f: &Path, args: &[&str]) -> String {
    let mut a = vec![args[0], p(f)];
    a.extend(&args[1..]);
    let (code, out, err) = graph(&a);
    assert_eq!(code, 0, "{args:?}\n{out}\n{err}");
    read(f)
}

/// The editor's view of `text`: its compile and graph.
fn model(text: &str) -> (Compiled, Graph) {
    let c = isoline_edit::doc::compile_at(text, 16);
    let g = graph::build(text, &c);
    (c, g)
}

fn node(g: &Graph, name: &str) -> usize {
    g.nodes
        .iter()
        .position(|n| {
            n.name == name
                && n.instance.is_none()
                && n.kind != Some(isoline_lang::ast::StmtKind::Out)
        })
        .unwrap_or_else(|| panic!("no node {name}"))
}

/// The statement of `out` `name`.
fn out_stmt(g: &Graph, name: &str) -> usize {
    g.nodes
        .iter()
        .find(|n| n.name == name && n.kind == Some(isoline_lang::ast::StmtKind::Out))
        .and_then(|n| n.stmt)
        .unwrap_or_else(|| panic!("no out {name}"))
}

fn stmt(g: &Graph, name: &str) -> usize {
    g.nodes[node(g, name)].stmt.unwrap()
}

fn input(g: &Graph, i: usize, name: &str) -> usize {
    g.nodes[i]
        .inputs
        .iter()
        .position(|p| p.name == name)
        .unwrap()
}

/// What the CLI writes for an editor result: formatted, as the file was.
fn formatted(before: &str, after: String) -> String {
    let clean = isoline_lang::fmt::format(before).is_ok_and(|f| f == before);
    match isoline_lang::fmt::format(&after) {
        Ok(f) if clean => f,
        _ => after,
    }
}

// ---- queries ----------------------------------------------------------------

#[test]
fn show_lists_nodes_rows_wires_and_diagnostics() {
    let f = copy("show", "bricks_blocks.isoline");
    let (code, out, err) = graph(&["show", p(&f), "--json"]);
    assert_eq!(code, 0, "{err}");
    let v = json(&out);
    assert_eq!(v["schema"], 1);
    let nodes = v["nodes"].as_array().unwrap();
    let by = |n: &str| nodes.iter().find(|x| x["name"] == n).unwrap();
    let mask = by("mask");
    assert_eq!(mask["kind"], "block");
    assert_eq!(mask["pos"], serde_json::json!([600, 80]));
    assert_eq!(mask["preview"], true);
    assert_eq!(mask["inputs"][0]["name"], "d");
    assert_eq!(mask["inputs"][0]["binding"]["kind"], "wire");
    assert_eq!(mask["inputs"][0]["binding"]["from"][0], "shape.s");
    assert_eq!(mask["inputs"][1]["binding"]["text"], "0.004");
    assert_eq!(mask["outputs"][0]["type"], "float");
    assert_eq!(by("shape")["doc"], "Chipped brick distance field");
    let uv = by("uv@height");
    assert_eq!(uv["instance"]["consumer"], "height");
    assert!(
        v["wires"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["from"] == "shape" && w["to"] == "mask" && w["input"] == "d")
    );
    assert_eq!(v["diagnostics"].as_array().unwrap().len(), 0);
    // The text form lists the same rows.
    let (code, out, _) = graph(&["show", p(&f)]);
    assert_eq!(code, 0);
    assert!(
        out.contains("mask             block  @(600, 80)  [preview]"),
        "{out}"
    );
    assert!(out.contains("in  d: sdf  ← shape.s"), "{out}");
}

#[test]
fn show_reports_diagnostics_of_a_broken_file() {
    let f = copy("show-broken", "cells.isoline");
    std::fs::write(&f, read(&f).replace("freq=scale", "freq=nope")).unwrap();
    let (code, out, _) = graph(&["show", p(&f), "--json"]);
    assert_eq!(code, 0);
    let v = json(&out);
    let d = &v["diagnostics"][0];
    assert_eq!(d["severity"], "error");
    assert!(d["message"].as_str().unwrap().contains("nope"), "{d}");
}

#[test]
fn node_shows_code_span_help_and_neighbours() {
    let f = copy("node", "cells.isoline");
    let (code, out, err) = graph(&["node", p(&f), "cells", "--json"]);
    assert_eq!(code, 0, "{err}");
    let v = json(&out);
    assert_eq!(v["schema"], 1);
    assert_eq!(v["code"], "let cells = worley(uv, freq=scale, jitter=0.9)");
    assert_eq!(v["span"]["line"], 4);
    assert_eq!(v["form"], "call");
    assert_eq!(v["op"], "worley");
    assert!(v["help"].as_str().unwrap().contains("worley"), "{v}");
    assert_eq!(v["deps"], serde_json::json!(["uv@cells", "scale"]));
    assert_eq!(v["users"], serde_json::json!(["height"]));
    // `out:NAME` picks the out of a let and an out that share a name.
    let (code, out, _) = graph(&["node", p(&f), "out:height", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(json(&out)["kind"], "out");
    let (code, out, _) = graph(&["node", p(&f), "height"]);
    assert_eq!(code, 0);
    assert!(out.starts_with("height           let"), "{out}");
    assert!(out.contains("--- line 5\nlet height ="), "{out}");
    // An unknown name is a usage error, with a suggestion.
    let (code, _, err) = graph(&["node", p(&f), "cels"]);
    assert_eq!(code, 2);
    assert!(err.contains("did you mean `cells`?"), "{err}");
}

#[test]
fn deps_and_users_traverse_with_depth() {
    let f = copy("deps", "cells.isoline");
    let (code, out, _) = graph(&["deps", p(&f), "out:height", "--json"]);
    assert_eq!(code, 0);
    let v = json(&out);
    let names: Vec<(&str, u64)> = v["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["name"].as_str().unwrap(), n["depth"].as_u64().unwrap()))
        .collect();
    assert_eq!(
        names,
        [
            ("height", 1),
            ("warped", 1),
            ("cells", 2),
            ("uv@warped", 2),
            ("uv@cells", 3),
            ("scale", 3)
        ]
    );
    let (_, out, _) = graph(&["deps", p(&f), "out:height", "--depth", "1", "--json"]);
    assert_eq!(json(&out)["nodes"].as_array().unwrap().len(), 2);
    let (code, out, _) = graph(&["users", p(&f), "scale"]);
    assert_eq!(code, 0);
    assert_eq!(
        out,
        "cells let\n  height let\n    height out\n    normal out\n    albedo out\n"
    );
}

#[test]
fn doc_finds_nodes_fns_builtins_and_implicit_values() {
    let f = copy("doc", "rings.isoline");
    let doc = |name: &str| {
        let (code, out, err) = graph(&["doc", p(&f), name, "--json"]);
        assert_eq!(code, 0, "{name}: {err}");
        json(&out)
    };
    assert_eq!(doc("ring")["found"], "fn");
    assert_eq!(doc("fbm")["found"], "builtin");
    assert!(doc("fbm")["text"].as_str().unwrap().contains("octaves"));
    assert_eq!(doc("uv")["found"], "implicit");
    assert_eq!(doc("shape")["found"], "node");
    let (code, out, _) = graph(&["doc", p(&f), "nothing_here", "--json"]);
    assert_eq!(code, 2);
    assert_eq!(json(&out)["ok"], false);
}

// ---- edits, each against the editor's own call ----------------------------

#[test]
fn add_matches_the_palette() {
    let f = copy("add", "bricks_blocks.isoline");
    let before = read(&f);
    let after = edit(&f, &["add", "fbm", "--from", "mask", "--at", "880,200"]);
    let (c, g) = model(&before);
    let i = node(&g, "mask");
    let from = palette::From {
        src: ports::source(&g.nodes, i, 0),
        ty: g.nodes[i].outputs[0].ty,
    };
    let entry = palette::items()
        .into_iter()
        .find(|it| it.name == "fbm")
        .unwrap()
        .entry;
    let r = palette::insert(&before, &c.file, entry, (880, 200), Some(&from)).unwrap();
    let want = formatted(&before, instances::with_own(&r.text, &r.name));
    assert_eq!(after, want);
    assert!(
        after.contains(
            "let fbm_1 = fbm(mask)
"
        ),
        "{after}"
    );
}

#[test]
fn add_quick_expression_and_name() {
    let f = copy("add-quick", "cells.isoline");
    let before = read(&f);
    let (code, out, err) = graph(&[
        "add",
        p(&f),
        "(_ + 7) / 4",
        "--from",
        "cells",
        "--at",
        "300,0",
        "--json",
    ]);
    assert_eq!(code, 0, "{err}");
    let v = json(&out);
    assert_eq!(v["new"], serde_json::json!(["expr"]));
    assert_eq!(v["written"], true);
    let (c, g) = model(&before);
    let i = node(&g, "cells");
    let from = palette::From {
        src: ports::source(&g.nodes, i, 0),
        ty: g.nodes[i].outputs[0].ty,
    };
    let q = quick::insert(&before, &c.file, "(_ + 7) / 4", (300, 0), Some(&from)).unwrap();
    assert_eq!(
        read(&f),
        formatted(&before, instances::with_own(&q.text, &q.name))
    );
    // --name names it; a param entry works without a source.
    let after = edit(&f, &["add", "param float", "--name", "amount2"]);
    assert!(
        after.contains("param amount2: float = 0.5 in 0.0..1.0"),
        "{after}"
    );
    // An unknown entry is refused, with a suggestion.
    let (code, _, err) = graph(&["add", p(&f), "fbmm"]);
    assert_eq!(code, 1);
    assert!(err.contains("did you mean `fbm`?"), "{err}");
}

/// #174: `graph add` shares the palette's defaults: only a bezier's `p`
/// takes uv; its control points draw a visible curve.
#[test]
fn add_bezier_wires_only_its_position() {
    let f = copy("add-bezier", "bricks_blocks.isoline");
    let after = edit(&f, &["add", "bezier", "--at", "880,200"]);
    assert!(
        after.contains("let bezier_1 = bezier(uv, vec2(0.2, 0.8), vec2(0.5, 0.2), vec2(0.8, 0.8))"),
        "{after}"
    );
}

/// #191: `graph add union` writes the shape placeholder into both inputs,
/// with no `#[uv]`; `show` reports them as placeholders, with no `uv` node
/// or wire.
#[test]
fn add_union_leaves_placeholder_inputs() {
    let f = copy("add-union", "bricks_blocks.isoline");
    let ph = palette::SDF_PLACEHOLDER;
    let after = edit(&f, &["add", "union", "--at", "880,200"]);
    assert!(
        after.contains(&format!("let union_1 = union({ph}, {ph})")),
        "{after}"
    );
    assert!(!after.contains("uv(-160"), "{after}");
    let (code, out, err) = graph(&["show", p(&f), "--json"]);
    assert_eq!(code, 0, "{err}");
    let v = json(&out);
    let nodes = v["nodes"].as_array().unwrap();
    let u = nodes.iter().find(|x| x["name"] == "union_1").unwrap();
    let want = serde_json::json!({ "kind": "placeholder", "text": ph });
    assert_eq!(u["inputs"][0]["binding"], want);
    assert_eq!(u["inputs"][1]["binding"], want);
    let wires = v["wires"].as_array().unwrap();
    assert!(!wires.iter().any(|w| w["to"] == "union_1"), "{out}");
    assert!(!nodes.iter().any(|n| n["name"] == "uv@union_1"), "{out}");
    let (code, out, err) = graph(&["node", p(&f), "union_1"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.contains(&format!("(unconnected: placeholder {ph})")),
        "{out}"
    );
}

#[test]
fn rm_matches_the_editor_delete() {
    let f = copy("rm", "bricks_blocks.isoline");
    let before = read(&f);
    let (code, out, _) = graph(&["rm", p(&f), "shape", "--json"]);
    assert_eq!(code, 0);
    let v = json(&out);
    assert_eq!(v["removed"], serde_json::json!(["shape"]));
    assert_eq!(v["changed"], serde_json::json!(["mask"]));
    let (c, g) = model(&before);
    let d = refactor::delete(&before, &c, &[stmt(&g, "shape")], &|_, _| None).unwrap();
    assert_eq!(read(&f), formatted(&before, d.text));
    // An implicit value's own node (#108).
    let before = read(&f);
    let after = edit(&f, &["rm", "uv@height"]);
    let (_, g) = model(&before);
    let want = instances::delete(&before, &[(stmt(&g, "height"), "uv".into())]).unwrap();
    assert_eq!(after, formatted(&before, want));
}

#[test]
fn rename_matches_the_editor() {
    let f = copy("rename", "bricks_blocks.isoline");
    let before = read(&f);
    let after = edit(&f, &["rename", "mask", "cutout"]);
    let (c, g) = model(&before);
    let want = refactor::rename(&before, &c, stmt(&g, "mask"), "cutout").unwrap();
    assert_eq!(after, formatted(&before, want));
    assert!(after.contains("let height = cutout *"), "{after}");
    // A reserved name is refused and nothing is written.
    let (code, _, err) = graph(&["rename", p(&f), "cutout", "uv"]);
    assert_eq!(code, 1, "{err}");
    assert_eq!(read(&f), after);
}

#[test]
fn mv_matches_the_editor() {
    let f = copy("mv", "cells.isoline");
    let before = read(&f);
    let after = edit(&f, &["mv", "cells", "203,-41"]);
    let (_, g) = model(&before);
    let c = isoline_lang::parser::parse(&before).file;
    let want = placement::set_positions(&before, &c, &[(stmt(&g, "cells"), 200, -40)]);
    assert_eq!(after, formatted(&before, want));
    assert!(after.contains("#[pos(200, -40)]\nlet cells"), "{after}");
}

#[test]
fn wire_and_unwire_match_the_canvas() {
    let f = copy("wire", "bricks_blocks.isoline");
    let before = read(&f);
    // Into a block input row.
    let after = edit(&f, &["wire", "gap", "mask.soft"]);
    let (c, g) = model(&before);
    let (from, to) = (node(&g, "gap"), node(&g, "mask"));
    let w = Wire::Port {
        from,
        out: 0,
        to,
        input: input(&g, to, "soft"),
    };
    let r = actions::wire(&before, &c, &g, w, &Replaced::new()).unwrap();
    assert_eq!(after, formatted(&before, r.done.text));
    assert!(after.contains("soft: float = gap)"), "{after}");
    // Unwire it again: the input reverts.
    let before = after;
    let after = edit(&f, &["unwire", "mask.soft"]);
    let (c, g) = model(&before);
    let to = node(&g, "mask");
    let k = input(&g, to, "soft");
    let e = *g.edges.iter().find(|e| e.to == to && e.input == k).unwrap();
    let w = actions::remove_wire(&g.nodes, &e);
    let r = actions::wire(&before, &c, &g, w, &Replaced::new()).unwrap();
    assert_eq!(after, formatted(&before, r.done.text));
    // Onto a plain node (an out): the canvas's Connect.
    let before = after;
    let after = edit(&f, &["wire", "shape", "out:height"]);
    let (c, g) = model(&before);
    let to = g
        .nodes
        .iter()
        .position(|n| n.name == "height" && n.kind == Some(isoline_lang::ast::StmtKind::Out))
        .unwrap();
    let w = Wire::Connect {
        from: node(&g, "shape"),
        out: 0,
        to,
    };
    let r = actions::wire(&before, &c, &g, w, &Replaced::new());
    // Whatever the editor does (an sdf into a float out is refused), the
    // CLI does the same.
    match r {
        Ok(r) => assert_eq!(after, formatted(&before, r.done.text)),
        Err(_) => unreachable!("the CLI succeeded where the editor refused"),
    }
}

/// `graph node --json`'s input rows of `name` in `f`, as `label` (wired)
/// or `label = value`.
fn rows(f: &Path, name: &str) -> Vec<String> {
    let (code, out, err) = graph(&["node", p(f), name, "--json"]);
    assert_eq!(code, 0, "{err}");
    json(&out)["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            let label = p["name"].as_str().unwrap();
            match p["binding"]["kind"].as_str() {
                Some("wire") => label.to_string(),
                _ => format!("{label} = {}", p["binding"]["text"].as_str().unwrap_or("?")),
            }
        })
        .collect()
}

#[test]
fn expression_rows_are_per_use_and_in_source_order() {
    // #179, #180: the CLI lists, wires and unwires an expression node's
    // rows as the canvas does: in source order, one per use.
    let d = std::env::temp_dir().join(format!("isoline-graph-test-{}-uses", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let f = d.join("uses.isoline");
    let src = "let outline_1 = fbm(uv)\nlet expr = 1 - outline_1\nout o = expr\n";
    std::fs::write(&f, src).unwrap();
    assert_eq!(rows(&f, "expr"), ["#1 = 1", "outline_1"]);
    let after = edit(&f, &["wire", "outline_1", "expr.#1"]);
    assert!(
        after.contains("let expr = outline_1 - outline_1\n"),
        "{after}"
    );
    assert_eq!(rows(&f, "expr"), ["outline_1", "outline_1"]);
    // Two rows share the label: the name alone is ambiguous, the place is
    // not.
    let (code, _, err) = graph(&["unwire", p(&f), "expr.outline_1"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("by its place (`#1`, `#2`)"), "{err}");
    let after = edit(&f, &["unwire", "expr.#2"]);
    assert!(after.contains("let expr = outline_1 - 0.0\n"), "{after}");
    assert_eq!(rows(&f, "expr"), ["outline_1", "#2 = 0.0"]);
    let after = edit(&f, &["unwire", "expr.outline_1"]);
    assert!(after.contains("let expr = 0.0 - 0.0\n"), "{after}");
    assert_eq!(rows(&f, "expr"), ["#1 = 0.0", "#2 = 0.0"]);
}

#[test]
fn literal_rows_never_share_a_label_with_a_name() {
    // #187: in `b = a - 0.4` the literal's row is `#2`, never a second `a`,
    // and `b.a` and `b.#2` name one row each.
    let d = std::env::temp_dir().join(format!("isoline-graph-test-{}-places", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let f = d.join("places.isoline");
    let src = "let a = uv.x\nlet b = a - 0.4\nout o = b\n";
    std::fs::write(&f, src).unwrap();
    assert_eq!(rows(&f, "b"), ["a", "#2 = 0.4"]);
    let after = edit(&f, &["wire", "a", "b.#2"]);
    assert!(after.contains("let b = a - a\n"), "{after}");
    assert_eq!(rows(&f, "b"), ["a", "a"]);
    let after = edit(&f, &["unwire", "b.#1"]);
    assert!(after.contains("let b = 0.0 - a\n"), "{after}");
    assert_eq!(rows(&f, "b"), ["#1 = 0.0", "a"]);
    let after = edit(&f, &["unwire", "b.a"]);
    assert!(after.contains("let b = 0.0 - 0.0\n"), "{after}");
}

#[test]
fn wire_refusals_write_nothing() {
    let f = copy("wire-refused", "bricks_blocks.isoline");
    let before = read(&f);
    // A type the input doesn't take.
    let (code, out, _) = graph(&["wire", p(&f), "gap", "shape.rows", "--json"]);
    assert_eq!(code, 1);
    let v = json(&out);
    assert_eq!(v["ok"], false);
    assert_eq!(v["op"], "wire");
    assert!(
        v["message"].as_str().unwrap().contains("float → int"),
        "{v}"
    );
    // A cycle.
    let (code, _, err) = graph(&["wire", p(&f), "mask", "shape.rows"]);
    assert_eq!(code, 1);
    assert!(err.contains("cycle"), "{err}");
    // No such input.
    let (code, _, err) = graph(&["wire", p(&f), "gap", "mask.nope"]);
    assert_eq!(code, 1);
    assert!(
        err.contains("has no input `nope` (it has d, soft)"),
        "{err}"
    );
    assert_eq!(read(&f), before);
}

#[test]
fn wire_uv_gives_the_consumer_its_own_node() {
    let f = copy("wire-uv", "bricks_blocks.isoline");
    edit(&f, &["add", "fbm", "--at", "880,400"]);
    let before = read(&f);
    edit(&f, &["unwire", "fbm_1.p"]);
    let unwired = read(&f);
    assert_ne!(unwired, before);
    let after = edit(&f, &["wire", "uv", "fbm_1.p"]);
    let (c, g) = model(&unwired);
    let to = node(&g, "fbm_1");
    let k = input(&g, to, "p");
    let w = Wire::Implicit {
        name: "uv",
        to,
        input: k,
    };
    let r = actions::wire(&unwired, &c, &g, w, &Replaced::new()).unwrap();
    let change = instances::Change::Set {
        owner: g.nodes[to].stmt.unwrap(),
        name: "uv".into(),
        at: instances::NEW_OFFSET,
    };
    let want = instances::apply(&r.done.text, &[change]);
    assert_eq!(after, formatted(&unwired, want));
    assert!(after.contains("uv(-160, 0)"), "{after}");
}

#[test]
fn set_matches_the_widgets() {
    let f = copy("set", "cells.isoline");
    let before = read(&f);
    let after = edit(&f, &["set", "cells.jitter", "0.5"]);
    let (c, g) = model(&before);
    let n = &g.nodes[node(&g, "cells")];
    let (_, r) = actions::set_value(
        &before,
        &c.file,
        n,
        input(&g, node(&g, "cells"), "jitter"),
        "0.5",
    )
    .unwrap();
    assert_eq!(after, formatted(&before, r.unwrap()));
    // An omitted argument is written by name; an int stays an int.
    let after = edit(&f, &["set", "cells.seed", "3"]);
    assert!(
        after.contains("worley(uv, freq=scale, jitter=0.5, seed=3)"),
        "{after}"
    );
    // A value of the wrong kind is refused before anything is written.
    let (code, _, err) = graph(&["set", p(&f), "cells.seed", "1.5"]);
    assert_eq!(code, 1);
    assert!(err.contains("not a whole number"), "{err}");
    assert_eq!(read(&f), after);
    // Block literals, colours and negative numbers.
    let f = copy("set-block", "bricks_blocks.isoline");
    let after = edit(&f, &["set", "mask.soft", "-0.25"]);
    assert!(after.contains("soft: float = -0.25"), "{after}");
}

#[test]
fn dup_promote_inline_collapse_preview_match_the_menu() {
    let f = copy("menu", "bricks_blocks.isoline");
    let check = |args: &[&str], want: &dyn Fn(&str, &Compiled, &Graph) -> String| {
        let before = read(&f);
        let after = edit(&f, args);
        let (c, g) = model(&before);
        assert_eq!(after, formatted(&before, want(&before, &c, &g)), "{args:?}");
        after
    };
    let t = check(&["dup", "mask"], &|t, c, g| {
        refactor::duplicate(t, &c.file, &[(stmt(g, "mask"), None)])
            .unwrap()
            .text
    });
    assert!(t.contains("block mask2("), "{t}");
    let t = check(&["promote", "height"], &|t, c, g| {
        refactor::promote(t, c, stmt(g, "height")).unwrap()
    });
    assert!(t.contains("block height("), "{t}");
    check(&["inline", "height"], &|t, c, g| {
        refactor::inline(t, c, stmt(g, "height")).unwrap()
    });
    let t = check(&["collapse", "shape"], &|t, c, g| {
        placement::set_flag(t, &c.file, stmt(g, "shape"), "collapsed", true)
    });
    assert!(t.contains("collapsed"), "{t}");
    check(&["collapse", "shape", "--off"], &|t, c, g| {
        placement::set_flag(t, &c.file, stmt(g, "shape"), "collapsed", false)
    });
    check(&["preview", "mask", "--off"], &|t, c, g| {
        placement::set_preview(t, &c.file, stmt(g, "mask"), &PreviewAttr::Off)
    });
    let t = check(&["preview", "shape"], &|t, c, g| {
        placement::set_preview(t, &c.file, stmt(g, "shape"), &PreviewAttr::On(None))
    });
    assert!(t.contains("preview"), "{t}");
    // An `out`'s export toggle and size (#152, #215), as its eye and size
    // field write them.
    let t = check(&["export", "orm", "--off"], &|t, c, g| {
        placement::set_export(t, &c.file, out_stmt(g, "orm"), false)
    });
    assert!(t.contains("export(false)"), "{t}");
    check(&["export", "orm"], &|t, c, g| {
        placement::set_export(t, &c.file, out_stmt(g, "orm"), true)
    });
    let t = check(&["size", "albedo", "2048x1024"], &|t, c, g| {
        placement::set_size(t, &c.file, out_stmt(g, "albedo"), Some((2048, 1024)))
    });
    assert!(t.contains("size(2048, 1024)"), "{t}");
    let t = check(&["size", "albedo", "512"], &|t, c, g| {
        placement::set_size(t, &c.file, out_stmt(g, "albedo"), Some((512, 512)))
    });
    assert!(t.contains("size(512)"), "{t}");
    let t = check(&["size", "albedo", "--off"], &|t, c, g| {
        placement::set_size(t, &c.file, out_stmt(g, "albedo"), None)
    });
    assert!(!t.contains("size("), "{t}");
    // Only an `out` has them.
    let (code, _, err) = graph(&["export", p(&f), "mask", "--off"]);
    assert_eq!(code, 1);
    assert!(err.contains("only an `out`"), "{err}");
    let (code, _, _) = graph(&["size", p(&f), "albedo"]);
    assert_eq!(code, 2, "a size or --off");
    // The same edits in `graph apply`.
    let ops = r#"[{"op": "export", "node": "orm", "on": false},
                  {"op": "size", "node": "albedo", "size": [256, 128]},
                  {"op": "size", "node": "normal", "size": 64}]"#;
    let (code, _, err) = graph_in(&["apply", p(&f), "-"], Some(ops));
    assert_eq!(code, 0, "{err}");
    let t = read(&f);
    assert!(
        t.contains("export(false)") && t.contains("size(256, 128)") && t.contains("size(64)"),
        "{t}"
    );
    let undo = r#"[{"op": "size", "node": "albedo", "on": false}]"#;
    let (code, _, err) = graph_in(&["apply", p(&f), "-"], Some(undo));
    assert_eq!(code, 0, "{err}");
    assert!(!read(&f).contains("size(256, 128)"));
}

#[test]
fn dry_run_prints_a_diff_and_writes_nothing() {
    let f = copy("dry", "cells.isoline");
    let before = read(&f);
    let (code, out, _) = graph(&["rename", p(&f), "warped", "wobble", "--dry-run"]);
    assert_eq!(code, 0);
    assert!(out.starts_with("--- a/"), "{out}");
    assert!(
        out.contains("\n-let warped = ") && out.contains("\n+let wobble = "),
        "{out}"
    );
    assert_eq!(read(&f), before);
    let (code, out, _) = graph(&["rename", p(&f), "warped", "wobble", "--dry-run", "--json"]);
    assert_eq!(code, 0);
    let v = json(&out);
    assert_eq!(v["written"], false);
    assert_eq!(v["edits"][0]["label"], "renamed warped → wobble");
    assert!(v["diff"].as_str().unwrap().contains("+let wobble"), "{v}");
    assert_eq!(read(&f), before);
}

#[test]
fn apply_is_all_or_nothing() {
    let f = copy("apply", "bricks_blocks.isoline");
    let before = read(&f);
    let dir = f.parent().unwrap();
    // The second edit fails: nothing is written.
    let bad = dir.join("bad.json");
    std::fs::write(
        &bad,
        r#"[{"op": "rename", "node": "mask", "to": "cutout"},
            {"op": "wire", "from": "nope", "to": "cutout.soft"}]"#,
    )
    .unwrap();
    let (code, out, _) = graph(&["apply", p(&f), p(&bad), "--json"]);
    assert_eq!(code, 1);
    let v = json(&out);
    assert_eq!(
        (v["edit"].as_u64(), v["op"].as_str()),
        (Some(1), Some("wire"))
    );
    assert_eq!(read(&f), before);
    // A result that would not compile is refused too.
    let broken = dir.join("broken.json");
    std::fs::write(
        &broken,
        r#"{"edits": [{"op": "add", "entry": "fbm", "name": "n", "at": [880, 400]},
                      {"op": "set", "to": "n.basis", "value": "bogus"}]}"#,
    )
    .unwrap();
    let (code, out, _) = graph(&["apply", p(&f), p(&broken), "--json"]);
    assert_eq!(code, 1, "{out}");
    assert_eq!(json(&out)["ok"], false);
    assert_eq!(read(&f), before);
    // A good list, from stdin, gives the same text as the edits one by one.
    let good = r#"[{"op": "rename", "node": "mask", "to": "cutout"},
                   {"op": "wire", "from": "gap", "to": "cutout.soft"},
                   {"op": "mv", "node": "cutout", "at": [640, 80]},
                   {"op": "collapse", "node": "shape"}]"#;
    let (code, out, err) = graph_in(&["apply", p(&f), "-", "--json"], Some(good));
    assert_eq!(code, 0, "{err}");
    let v = json(&out);
    assert_eq!(v["edits"].as_array().unwrap().len(), 4);
    let batched = read(&f);
    let g = copy("apply-one-by-one", "bricks_blocks.isoline");
    edit(&g, &["rename", "mask", "cutout"]);
    edit(&g, &["wire", "gap", "cutout.soft"]);
    edit(&g, &["mv", "cutout", "640,80"]);
    edit(&g, &["collapse", "shape"]);
    assert_eq!(batched, read(&g));
}

#[test]
fn errors_are_json_in_json_mode() {
    let f = root().join("examples/no-such-file.isoline");
    let (code, out, _) = graph(&["show", p(&f), "--json"]);
    assert_eq!(code, 3);
    let v = json(&out);
    assert_eq!(
        (v["ok"].as_bool(), v["type"].as_str()),
        (Some(false), Some("error"))
    );
    let (code, out, _) = graph(&["rename", p(&f), "a", "b", "--json"]);
    assert_eq!(code, 3);
    assert_eq!(json(&out)["schema"], 1);
}

/// Every example: each `let` and block can be renamed and back, and one
/// duplicated, through the CLI, and stays compiling and formatted.
#[test]
fn every_example_round_trips_rename_and_dup() {
    for name in [
        "bricks.isoline",
        "bricks_blocks.isoline",
        "cells.isoline",
        "marble.isoline",
        "rings.isoline",
        "shapes.isoline",
        "swatches.isoline",
        "tiles.isoline",
    ] {
        let f = copy(&format!("every-{name}"), name);
        let before = read(&f);
        let (code, out, _) = graph(&["show", p(&f), "--json"]);
        assert_eq!(code, 0, "{name}");
        let v = json(&out);
        let lets: Vec<String> = v["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|n| n["kind"] == "let" || n["kind"] == "block")
            .map(|n| n["name"].as_str().unwrap().to_string())
            .collect();
        assert!(!lets.is_empty(), "{name}");
        // A name that reads as a swizzle (`b`) or is a builtin's (`star`)
        // can't be renamed back to: the editor refuses it too.
        let back = |l: &&String| {
            !isoline_lang::ast::is_swizzle(l) && isoline_lang::builtins::lookup(l).is_empty()
        };
        for l in lets.iter().filter(back) {
            edit(&f, &["rename", l, "zz_tmp"]);
            edit(&f, &["rename", "zz_tmp", l]);
        }
        assert_eq!(read(&f), before, "{name}");
        let (code, out, err) = graph(&["dup", p(&f), &lets[0], "--dry-run", "--json"]);
        assert_eq!(code, 0, "{name}: {err}");
        assert_eq!(json(&out)["new"].as_array().unwrap().len(), 1, "{name}");
    }
}
