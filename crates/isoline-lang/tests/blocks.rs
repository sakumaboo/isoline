//! Checker tests for `block` items (docs/reference/language.md): the closed scope,
//! references to outputs, every block diagnostic, the attribute warnings, the
//! per-block info on `Compiled`, and locality of errors.

use isoline_core::Type;
use isoline_lang::{Compiled, Diagnostic, Options, Span, Wire, compile, render};

fn opts() -> Options {
    Options {
        width: 16,
        height: 16,
        ..Options::default()
    }
}

fn c(src: &str) -> Compiled {
    compile(src, &opts())
}

fn codes(src: &str) -> Vec<&'static str> {
    c(src).diagnostics.iter().map(|d| d.code).collect()
}

/// The single diagnostic of `src`, which must have exactly one.
fn one(src: &str) -> Diagnostic {
    let d = c(src).diagnostics;
    assert_eq!(d.len(), 1, "{src}\n{d:#?}");
    d.into_iter().next().unwrap()
}

fn clean(src: &str) -> Compiled {
    let r = c(src);
    let shown: Vec<String> = r
        .diagnostics
        .iter()
        .map(|d| render(d, "t.isoline", src, false))
        .collect();
    assert!(r.diagnostics.is_empty(), "{}", shown.join("\n"));
    r
}

fn text(src: &str, s: Span) -> &str {
    &src[s.range()]
}

fn primary_text<'a>(src: &'a str, d: &Diagnostic) -> &'a str {
    text(src, d.primary.as_ref().unwrap().span)
}

fn label(d: &Diagnostic) -> &str {
    &d.primary.as_ref().unwrap().message
}

pub const BRICKS_BLOCKS: &str = "// bricks, block form
param rows: int = 8
param cols: int = 4
param gap = 0.03 in 0.0..0.1

set seed = 7

#[pos(40, 80), doc(\"Chipped brick distance field\")]
block shape(rows: int = rows, cols: int = cols, gap: float = gap) -> s: sdf {
    let b = bricks(uv, rows=rows, cols=cols, offset=0.5, gap=gap)
    let chip = fbm(uv, freq=16, octaves=4) * 0.04
    (b + chip) |> round(0.01)
}

#[pos(320, 80), preview]
block mask(d: sdf = shape, soft: float = 0.004) -> m: float {
    d |> fill(soft=soft)
}

let height = mask * (0.85 + 0.15 * perlin(uv, freq=24))

out height = height
out normal = normal_from_height(height, strength=3.0)
out albedo = gradient_map(height, [0.0: #2b1d14, 0.6: #8a4b2f, 1.0: #c47a52])
out orm = pack(r=1.0 - 0.3 * (1.0 - mask), g=mix(0.9, 0.6, mask), b=0.0)
";

const TERRAIN: &str = "param scale: int = 6 in 1..32

#[pos(40, 60), doc(\"Ridged heightfield with a coast mask\")]
block terrain(freq: int = scale, sea: float = 0.45) -> (height: float, coast: float) {
    let h = ridged(uv, freq=freq, octaves=5)
    (height: h, coast: h |> smoothstep(sea - 0.02, sea + 0.02))
}

let warp = curl(uv, freq=3) * 0.02
let warped = terrain.height.at(uv + warp)      // re-evaluates terrain at uv + warp

out height = warped
out coast = terrain.coast
out normal = normal_from_height(warped, strength=2.0)
";

#[test]
fn worked_examples_compile_cleanly() {
    let r = clean(BRICKS_BLOCKS);
    assert_eq!(r.program.unwrap().outputs.len(), 4);
    let r = clean(TERRAIN);
    assert_eq!(r.outputs.len(), 3);
}

#[test]
fn block_info_on_compiled() {
    let src = BRICKS_BLOCKS;
    let r = clean(src);
    assert_eq!(r.blocks.len(), 2);
    let shape = &r.blocks[0];
    assert_eq!(shape.name, "shape");
    assert_eq!(text(src, shape.name_span), "shape");
    assert_eq!(r.file.stmts[shape.stmt].name.name, "shape");
    assert_eq!(
        text(src, shape.header_span),
        "block shape(rows: int = rows, cols: int = cols, gap: float = gap) -> s: sdf"
    );
    assert!(text(src, shape.body_span).starts_with("{\n    let b"));
    assert!(text(src, shape.body_span).ends_with("round(0.01)\n}"));
    assert!(text(src, shape.span).starts_with("block shape("));
    assert_eq!(shape.attr_groups.len(), 1);
    assert_eq!(
        text(src, shape.attr_groups[0]),
        "#[pos(40, 80), doc(\"Chipped brick distance field\")]"
    );
    let attrs: Vec<(&str, &str)> = shape
        .attrs
        .iter()
        .map(|(n, s)| (n.as_str(), text(src, *s)))
        .collect();
    assert_eq!(
        attrs,
        [
            ("pos", "pos(40, 80)"),
            ("doc", "doc(\"Chipped brick distance field\")")
        ]
    );
    let ins: Vec<(&str, Option<Type>, &str, Option<Wire>)> = shape
        .inputs
        .iter()
        .map(|i| {
            (
                i.name.as_str(),
                i.ty,
                text(src, i.binding_span.unwrap()),
                i.wire.clone(),
            )
        })
        .collect();
    let wire = |n: &str| {
        Some(Wire {
            node: n.into(),
            output: None,
        })
    };
    assert_eq!(
        ins,
        [
            ("rows", Some(Type::Int), "rows", wire("rows")),
            ("cols", Some(Type::Int), "cols", wire("cols")),
            ("gap", Some(Type::Float), "gap", wire("gap")),
        ]
    );
    assert_eq!(text(src, shape.inputs[0].span), "rows: int = rows");
    assert_eq!(text(src, shape.inputs[0].name_span), "rows");
    assert_eq!(shape.outputs.len(), 1);
    assert_eq!(shape.outputs[0].name, "s");
    assert_eq!(shape.outputs[0].ty, Some(Type::Sdf));
    assert_eq!(text(src, shape.outputs[0].span), "s: sdf");

    let mask = &r.blocks[1];
    assert_eq!(mask.inputs[0].wire, wire("shape"));
    assert_eq!(mask.inputs[0].ty, Some(Type::Sdf));
    // A literal is a widget, not a wire.
    assert_eq!(mask.inputs[1].wire, None);
    assert_eq!(mask.outputs[0].ty, Some(Type::Float));

    // `block.output` wires, inferred types, and unannotated outputs.
    let src = format!(
        "{TERRAIN}\nblock blur(h = terrain.height, k = 2 * scale, p = uv) -> (o) {{\n    (o: h * k)\n}}\nout b = blur"
    );
    let r = clean(&src);
    let blur = &r.blocks[1];
    assert_eq!(
        blur.inputs[0].wire,
        Some(Wire {
            node: "terrain".into(),
            output: Some("height".into())
        })
    );
    assert_eq!(blur.inputs[0].ty, Some(Type::Float));
    assert_eq!(blur.inputs[1].wire, None, "an expression is inline code");
    assert_eq!(blur.inputs[1].ty, Some(Type::Int));
    assert_eq!(blur.inputs[2].wire, None, "`uv` is not a node");
    assert_eq!(blur.outputs[0].ty, Some(Type::Float));
}

#[test]
fn block_info_survives_check_errors() {
    let r = c("block m(d) -> m {\n    d\n}\nout o = m");
    assert!(r.has_errors());
    assert_eq!(r.blocks.len(), 1);
    let i = &r.blocks[0].inputs[0];
    assert_eq!((i.ty, i.binding_span, &i.wire), (None, None, &None));
}

#[test]
fn references_to_outputs() {
    let pre = "block mask(d = uv.x) -> m: float {\n    d * 2\n}\n";
    for use_ in [
        "mask",
        "mask.m",
        "mask.x",
        "mask.invert",
        "mask.at(uv * 2)",
        "mask.m.at(uv * 2)",
        "invert(mask)",
        "mask |> invert",
        "(mask)",
    ] {
        clean(&format!("{pre}out o = {use_}"));
    }
    // Swizzles apply to the output.
    let d = one(&format!("{pre}out o = mask.xy"));
    assert_eq!(d.code, "E0305");
    // Outputs can feed later blocks' bindings.
    clean(&format!(
        "{pre}block twice(a = mask, b = mask.m) -> t {{\n    a + b\n}}\nout o = twice"
    ));
}

#[test]
fn constness_flows_through_ports() {
    // `freq` is a const int argument; it reaches `perlin` through a port bound
    // to a param, and through a literal.
    clean(
        "param f: int = 4\nblock n(freq: int = f, k = 3) -> v {\n    perlin(uv, freq=freq) + fbm(uv, octaves=k)\n}\nout o = n",
    );
    let d = one("block n(freq = uv.x) -> v {\n    perlin(uv, freq=freq)\n}\nout o = n");
    assert_eq!(d.code, "E0303");
}

#[test]
fn bindings_are_checked_in_the_enclosing_scope() {
    // `b = a` binds to the top-level `a` (0.25), not to the input `a`.
    let src = "let a = 0.25\nblock f(a = 1, b = a) -> o {\n    a + b\n}\nout o = f";
    let flat = "out o = 1 + 0.25";
    let ir = |s: &str| clean(s).program.unwrap().to_string();
    assert_eq!(ir(src), ir(flat));
}

#[test]
fn e0214_names_outside_the_block() {
    let src = "param gap = 0.03 in 0.0..0.1\nlet shape = circle(uv - 0.5, 0.3)\n\nblock mask(d: sdf = shape) -> m: float {\n    d |> fill(soft=gap)\n}\nout o = mask";
    let d = one(src);
    assert_eq!(d.code, "E0214");
    assert_eq!(d.message, "`gap` is not visible inside block `mask`");
    assert_eq!(primary_text(src, &d), "gap");
    assert_eq!(label(&d), "defined outside this block");
    assert_eq!(d.secondary[0].message, "defined here");
    assert_eq!(text(src, d.secondary[0].span), "gap");
    assert_eq!(d.secondary[0].span.start, 6);
    assert_eq!(
        d.notes,
        [
            "a block body sees only its inputs, builtins and `uv`, `texel`, `pi`, `tau`",
            "add an input: `block mask(…, gap = gap)`"
        ]
    );
    let r = render(&d, "bricks.isoline", src, false);
    assert!(
        r.contains("error[E0214]: `gap` is not visible inside block `mask`"),
        "{r}"
    );

    // Lets, other blocks and names defined after the block are not visible either.
    for (body, name) in [
        ("shape", "shape"),
        ("other", "other"),
        ("later", "later"),
        ("mask", "mask"),
    ] {
        let src = format!(
            "let shape = 1\nblock other() -> v {{\n    1\n}}\nblock mask(d = 1) -> m {{\n    d + {body}\n}}\nlet later = 2\nout o = mask"
        );
        let d = one(&src);
        assert_eq!(d.code, "E0214", "{body}");
        assert!(d.message.starts_with(&format!("`{name}` is not visible")));
    }
    // Implicit values and builtins are visible.
    clean(
        "block m() -> m {\n    uv.x + texel.x + pi + tau + true + false + perlin(uv)\n}\nout o = m",
    );
}

#[test]
fn body_lets_are_define_before_use() {
    let src = "block m(d = 1) -> m {\n    let a = b\n    let b = d\n    a\n}\nout o = m";
    let d = one(src);
    assert_eq!(d.code, "E0201");
    assert_eq!(d.message, "`b` is used before it is defined");
    assert_eq!(d.secondary[0].message, "defined later here");
    // The tail sees every let.
    clean("block m(d = 1) -> m {\n    let a = d\n    let b = a * 2\n    a + b\n}\nout o = m");
}

#[test]
fn e0215_unknown_output() {
    let src = TERRAIN.replace("terrain.height.at", "terrain.heigth.at");
    let d = one(&src);
    assert_eq!(d.code, "E0215");
    assert_eq!(d.message, "block `terrain` has no output `heigth`");
    assert_eq!(primary_text(&src, &d), "heigth");
    assert_eq!(label(&d), "did you mean `height`?");
    assert_eq!(d.notes, ["outputs of `terrain`: `height`, `coast`"]);
    let src = TERRAIN.replace("terrain.coast", "terrain.qqq");
    assert_eq!(label(&one(&src)), "not an output");
}

#[test]
fn e0216_bare_reference_to_several_outputs() {
    for bad in [
        "terrain",
        "terrain.at(uv + warp)",
        "(terrain).height",
        "terrain.x",
    ] {
        let src = TERRAIN.replace("terrain.coast", bad);
        let r = c(&src);
        let d = r
            .diagnostics
            .iter()
            .find(|d| d.code == "E0216")
            .unwrap_or_else(|| panic!("{bad}: {:?}", r.diagnostics));
        assert_eq!(d.message, "block `terrain` has several outputs");
        assert_eq!(label(d), "pick one: `terrain.height` or `terrain.coast`");
        assert_eq!(
            d.notes,
            ["only a block with one output can be used by its name alone"]
        );
        assert_eq!(primary_text(&src, d), "terrain");
    }
    assert_eq!(
        codes(&TERRAIN.replace("terrain.coast", "terrain")),
        ["E0216"]
    );
}

#[test]
fn e0217_tail_does_not_match_outputs() {
    let block =
        |outs: &str, tail: &str| format!("block t(n = 1) -> {outs} {{\n    {tail}\n}}\nout o = 1");
    let cases = [
        (
            block("(p, q)", "(p: n)"),
            "output `q` of block `t` is not given",
            "(p: n)",
        ),
        (
            block("(p, q)", "(p: n, q: n, k: n)"),
            "block `t` has no output `k`",
            "k",
        ),
        (
            block("(p, q)", "(p: n, q: n, p: n)"),
            "output `p` is given twice",
            "p",
        ),
        (
            block("(p, q)", "n * 2"),
            "block `t` declares 2 outputs; end the body with `(p: …, q: …)`",
            "n * 2",
        ),
        (block("p", "(q: n)"), "block `t` has no output `q`", "q"),
    ];
    for (src, msg, at) in cases {
        let r = c(&src);
        let d = r
            .diagnostics
            .iter()
            .find(|d| d.message == msg)
            .unwrap_or_else(|| panic!("{src}: {:?}", r.diagnostics));
        assert_eq!(d.code, "E0217");
        assert_eq!(primary_text(&src, d), at, "{msg}");
        let decl = d.secondary.last().unwrap();
        assert_eq!(decl.message, "outputs declared here");
        assert!(text(&src, decl.span).contains('p'));
        assert!(r.diagnostics.iter().all(|d| d.code == "E0217"), "{src}");
    }
    // A one-entry named tail works for a single output, in either output form.
    clean("block t(n = 1) -> p {\n    (p: n)\n}\nout o = t");
    clean("block t(n = 1) -> (p: float) {\n    n\n}\nout o = t.p");
}

#[test]
fn e0218_bad_output_names() {
    for (name, note) in [
        ("xy", "`t.xy` would read as a swizzle"),
        ("rgb", "`t.rgb` would read as a swizzle"),
        (
            "invert",
            "`t.invert` would read as a call to the builtin `invert`",
        ),
        ("uv", "`uv` is a builtin value"),
        ("pi", "`pi` is a builtin value"),
    ] {
        let src = format!("block t(n = 1) -> {name} {{\n    n\n}}\nout o = 1");
        let d = one(&src);
        assert_eq!(d.code, "E0218", "{name}");
        assert_eq!(d.message, format!("`{name}` cannot be an output name"));
        assert_eq!(label(&d), "choose another name");
        assert_eq!(d.notes, [note]);
        assert_eq!(primary_text(&src, &d), name);
    }
}

#[test]
fn e0219_declared_twice() {
    let src = "block t(n = 1, n = 2) -> p {\n    n\n}\nout o = t";
    let d = one(src);
    assert_eq!(d.code, "E0219");
    assert_eq!(d.message, "`n` is declared twice in block `t`");
    assert_eq!(label(&d), "declared again here");
    assert_eq!(d.primary.as_ref().unwrap().span.start, 15);
    assert_eq!(d.secondary[0].message, "first declared here");
    assert_eq!(d.secondary[0].span.start, 8);

    let src = "block t(n = 1) -> (p, p) {\n    (p: n)\n}\nout o = 1";
    let d = one(src);
    assert_eq!(d.code, "E0219");
    assert_eq!(d.message, "`p` is declared twice in block `t`");
    // An input and an output may share a name.
    clean("let h = uv.x\nblock blur(h = h) -> h {\n    h * 0.5\n}\nout o = blur");
}

#[test]
fn e0220_unconnected_inputs() {
    let src = "block t(n) -> p {\n    n * 2\n}\nout o = t";
    let d = one(src);
    assert_eq!(d.code, "E0220");
    assert_eq!(d.message, "input `n` of block `t` is not connected");
    assert_eq!(label(&d), "no value");
    assert_eq!(primary_text(src, &d), "n");
    assert_eq!(
        d.notes,
        [
            "wire it with `n = NAME` or give it a value",
            "an unconnected input needs a type: `n: float`"
        ]
    );
    // With a type: one error, and the body is checked with that type.
    let d = one("block t(n: vec2) -> p {\n    n.y * 2\n}\nout o = t");
    assert_eq!(d.code, "E0220");
    assert_eq!(d.notes, ["wire it with `n = NAME` or give it a value"]);
    let r = c("block t(n: float) -> p {\n    n.y\n}\nout o = t");
    assert_eq!(
        r.diagnostics.iter().map(|d| d.code).collect::<Vec<_>>(),
        ["E0220", "E0305"]
    );
}

#[test]
fn existing_codes_extended_to_blocks() {
    // E0201: a binding uses a later name, or the block itself.
    for b in ["later", "t"] {
        let d = one(&format!(
            "block t(n = {b}) -> p {{\n    n\n}}\nlet later = 1\nout o = t"
        ));
        assert_eq!(d.code, "E0201", "{b}");
        assert_eq!(d.message, format!("`{b}` is used before it is defined"));
    }
    // E0202: a block called like a function.
    let d = one("block mask(d = 1) -> m {\n    d\n}\nout o = mask(uv)");
    assert_eq!(d.code, "E0202");
    assert_eq!(
        d.notes,
        ["`mask` is a block; reference its output as `mask` or `mask.m`"]
    );
    // E0207: a block, an input or a body `let` redefines a name.
    for src in [
        "let t = 1\nblock t(n = 1) -> p {\n    n\n}\nout o = 1",
        "block uv(n = 1) -> p {\n    n\n}\nout o = 1",
        "block t(uv = 1) -> p {\n    1\n}\nout o = t",
        "block t(n = 1) -> p {\n    let n = 2\n    n\n}\nout o = t",
        "block t(n = 1) -> p {\n    let k = 2\n    let k = 3\n    k\n}\nout o = t",
    ] {
        assert_eq!(codes(src), ["E0207"], "{src}");
    }
    // E0301: annotation mismatches on inputs and outputs.
    let src = "block t(n: vec2 = 1.0, c: float = uv) -> p: sdf {\n    n.x\n}\nout o = t";
    let r = c(src);
    let msgs: Vec<(&str, &str)> = r
        .diagnostics
        .iter()
        .map(|d| (d.code, primary_text(src, d)))
        .collect();
    assert_eq!(msgs, [("E0301", "uv"), ("E0301", "n.x")]);
    assert_eq!(
        r.diagnostics[0].secondary[0].message,
        "expected because of this annotation"
    );
    // E0306: stops cannot flow through a block.
    for src in [
        "block t(s = [0: 0, 1: 1]) -> p {\n    1\n}\nout o = t",
        "block t(n = 1) -> p {\n    [0: n, 1: 1]\n}\nout o = t",
    ] {
        assert_eq!(codes(src), ["E0306"], "{src}");
    }
}

#[test]
fn attribute_warnings() {
    let d = one("#[poss(1, 2)]\nlet a = 1\nout o = a");
    assert_eq!(d.code, "W0005");
    assert_eq!(d.message, "unknown attribute `poss`");
    assert_eq!(label(&d), "did you mean `pos`?");
    assert_eq!(
        d.notes,
        [
            "known attributes: `pos`, `preview`, `collapsed`, `color`, `doc`, `uv`, `texel`, `pi`, `tau`, `export`, `size`"
        ]
    );
    assert_eq!(label(&one("#[zzzzz]\nlet a = 1\nout o = a")), "ignored");

    for (attr, msg, at) in [
        ("pos(1)", "attribute `pos` expects two numbers", "1"),
        ("pos(1, uv)", "attribute `pos` expects two numbers", "1, uv"),
        ("pos", "attribute `pos` expects two numbers", "pos"),
        (
            "preview(1)",
            "attribute `preview` expects no arguments",
            "1",
        ),
        (
            "collapsed(\"x\")",
            "attribute `collapsed` expects no arguments",
            "\"x\"",
        ),
        (
            "color(1)",
            "attribute `color` expects a colour literal",
            "1",
        ),
        ("doc(1)", "attribute `doc` expects a string", "1"),
        ("uv(1)", "attribute `uv` expects two numbers", "1"),
        (
            "texel(x, 1)",
            "attribute `texel` expects two numbers",
            "x, 1",
        ),
        // An `out`'s export settings (#152, #215).
        (
            "export(1)",
            "attribute `export` expects no arguments, `true` or `false`",
            "1",
        ),
        (
            "export(true, false)",
            "attribute `export` expects no arguments, `true` or `false`",
            "true, false",
        ),
        (
            "size(0)",
            "attribute `size` expects one or two whole numbers in 1..=16384",
            "0",
        ),
        (
            "size(1.5, 2)",
            "attribute `size` expects one or two whole numbers in 1..=16384",
            "1.5, 2",
        ),
        (
            "size",
            "attribute `size` expects one or two whole numbers in 1..=16384",
            "size",
        ),
        (
            "size(16385)",
            "attribute `size` expects one or two whole numbers in 1..=16384",
            "16385",
        ),
    ] {
        let src = format!("#[{attr}]\nlet a = 1\nout o = a");
        let d = one(&src);
        assert_eq!(d.code, "W0006", "{attr}");
        assert_eq!(d.message, msg);
        assert_eq!(primary_text(&src, &d), at);
        assert_eq!(label(&d), "ignored");
    }
    clean(
        "#[export(false), size(2048, 1024)]
out o = uv.x
#[export, size(64)]
out p = uv.y",
    );
    // `uv` and `texel` instances (#94) take two numbers, like `pos`.
    clean("#[pos(200, 0), uv(-160, 0)]\nlet a = uv.x\n#[texel(-1.5, 2)]\nout o = a + texel.x");
    // Valid forms: negative and float positions, every colour form.
    clean(
        "#[pos(-1.5, 2), preview, collapsed, color(#fff), doc(\"x\")]\nlet a = 1\n#[color(#ffb000aa)]\nout o = a",
    );

    // Given twice: the last one wins.
    let src = "#[pos(1, 2)]\n#[pos(3, 4)]\nlet a = 1\nout o = a";
    let r = c(src);
    assert_eq!(r.diagnostics.len(), 1);
    let d = &r.diagnostics[0];
    assert_eq!(d.code, "W0007");
    assert_eq!(d.message, "attribute `pos` is given twice");
    assert_eq!(primary_text(src, d), "pos(3, 4)");
    assert_eq!(label(d), "this one is used");
    assert_eq!(d.secondary[0].message, "this one is ignored");
    assert_eq!(text(src, d.secondary[0].span), "pos(1, 2)");
    // Warnings never stop a bake.
    assert!(r.program.is_some());
}

#[test]
fn preview_names_a_block_output() {
    let block = |attr: &str| {
        format!(
            "#[{attr}]
block two() -> (lo: float, dir: vec2) {{
    (lo: uv.x, dir: uv)
}}
out o = two.lo"
        )
    };
    let chosen = |attr: &str| c(&block(attr)).blocks[0].preview_output.clone();
    // No argument, or an output's name: no warning.
    clean(&block("preview"));
    assert_eq!(chosen("preview"), None);
    clean(&block("preview(dir)"));
    assert_eq!(chosen("preview(dir)"), Some("dir".into()));
    clean(&block("preview(lo)"));

    // An unknown output: a warning on the argument; the first output shows.
    let src = block("preview(hi)");
    let d = one(&src);
    assert_eq!(d.code, "W0006");
    assert_eq!(d.message, "attribute `preview` expects an output of `two`");
    assert_eq!(primary_text(&src, &d), "hi");
    assert_eq!(label(&d), "ignored");
    assert_eq!(d.notes, ["outputs: `lo`, `dir`"]);
    assert_eq!(chosen("preview(hi)"), None);

    // Any other form.
    for (attr, at) in [
        ("preview(\"lo\")", "\"lo\""),
        ("preview(lo, dir)", "lo, dir"),
        ("preview(1)", "1"),
    ] {
        let src = block(attr);
        let d = one(&src);
        assert_eq!(d.code, "W0006", "{attr}");
        assert_eq!(
            d.message,
            "attribute `preview` expects no arguments or an output name"
        );
        assert_eq!(primary_text(&src, &d), at);
        assert_eq!(label(&d), "ignored");
        assert_eq!(chosen(attr), None);
    }

    // The last `preview` wins.
    let src = block("preview(dir), preview(lo)");
    assert_eq!(one(&src).code, "W0007");
    assert_eq!(chosen("preview(dir), preview(lo)"), Some("lo".into()));

    // Not on a block: no arguments, as before.
    let d = one("#[preview(a)]
let a = 1
out o = a");
    assert_eq!(d.code, "W0006");
    assert_eq!(d.message, "attribute `preview` expects no arguments");
}

/// Errors introduced inside one block body are reported only inside that body
/// or at the wires that use its outputs (issue #4).
#[test]
fn errors_stay_local_to_the_block() {
    let base = BRICKS_BLOCKS;
    let shape = clean(base).blocks[0].clone();
    let body = |src: &str| {
        let r = c(src);
        assert!(
            !r.blocks.is_empty(),
            "{src}
{:?}",
            r.diagnostics
        );
        (r.blocks[0].body_span, r)
    };
    let mutations = [
        // unknown function, unknown name, top-level name, type error,
        // wrong argument, const-ness, a stray gradient, sdf + sdf, a bad argument type
        ("bricks(uv,", "brick(uv,"),
        ("* 0.04", "* (chipp)"),
        ("* 0.04", "* (height)"),
        ("* 0.04", "* (uv)"),
        ("octaves=4", "octave=4"),
        ("octaves=4", "octaves=uv.x"),
        ("(b + chip)", "(b + [0: 1])"),
        ("(b + chip)", "(b + b)"),
        ("let chip = fbm(uv", "let chip = fbm(vec3(uv, 1)"),
    ];
    for (from, to) in mutations {
        let pos = base.find("{\n    let b").unwrap();
        let (head, tail) = base.split_at(pos);
        let src = format!("{head}{}", tail.replacen(from, to, 1));
        let (span, r) = body(&src);
        assert!(r.has_errors(), "{to}");
        for d in &r.diagnostics {
            let p = d.primary.as_ref().unwrap().span;
            let inside = span.start <= p.start && p.end <= span.end;
            assert!(
                inside,
                "`{to}`: {} reported outside the body of `shape`:\n{}",
                d.code,
                render(d, "t.isoline", &src, false)
            );
        }
    }
    // The other block's body, and everything else, is untouched by the errors:
    // the block info is still complete.
    let src = base.replacen("* 0.04", "* (chipp)", 1);
    let r = c(&src);
    assert_eq!(r.blocks.len(), 2);
    assert_eq!(r.blocks[0].inputs.len(), shape.inputs.len());
    assert_eq!(r.blocks[1].inputs[0].ty, Some(Type::Sdf));

    // An output whose type changes is reported at the wires that use it.
    let src = base.replacen("-> s: sdf", "-> s: vec2", 1).replacen(
        "(b + chip) |> round(0.01)",
        "vec2(b, chip)",
        1,
    );
    let r = c(&src);
    assert!(r.has_errors());
    let wire = r.blocks[1].inputs[0].binding_span.unwrap();
    for d in &r.diagnostics {
        let p = d.primary.as_ref().unwrap().span;
        assert!(
            wire.start <= p.start && p.end <= wire.end,
            "{}",
            render(d, "t.isoline", &src, false)
        );
    }
}

// ---- lowering (#5): blocks are inlined, so block and flat forms give identical IR ----

fn ir(src: &str) -> String {
    clean(src).program.unwrap().to_string()
}

/// The flat form of [`BRICKS_BLOCKS`]: `examples/bricks.isoline`.
fn bricks_flat() -> String {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/bricks.isoline");
    std::fs::read_to_string(path).unwrap()
}

#[test]
fn bricks_block_form_lowers_to_identical_ir() {
    assert_eq!(ir(BRICKS_BLOCKS), ir(&bricks_flat()));
    // Also at another size and with overrides (params reach the body through ports).
    let o = Options {
        width: 37,
        height: 21,
        params: vec![("rows".into(), vec![5.0]), ("gap".into(), vec![0.05])],
        seed: 3,
        ..Options::default()
    };
    let a = compile(BRICKS_BLOCKS, &o).program.unwrap().to_string();
    let b = compile(&bricks_flat(), &o).program.unwrap().to_string();
    assert_eq!(a, b);
}

#[test]
fn terrain_block_form_lowers_to_identical_ir() {
    let flat = "param scale: int = 6 in 1..32

let terrain_h = ridged(uv, freq=scale, octaves=5)
let terrain_coast = terrain_h |> smoothstep(0.45 - 0.02, 0.45 + 0.02)
let warp = curl(uv, freq=3) * 0.02
let warped = terrain_h.at(uv + warp)

out height = warped
out coast = terrain_coast
out normal = normal_from_height(warped, strength=2.0)
";
    assert_eq!(ir(TERRAIN), ir(flat));
}

#[test]
fn at_on_a_block_output_matches_the_flat_form() {
    // `mask.at(q)` re-evaluates `mask` and the `shape` it is wired to at `q`;
    // only the literal `soft` stays constant (docs/reference/language.md).
    let shifted = "let shifted = mask.at(uv + vec2(0.5 / cols, 0.0))\nout shifted = shifted\n";
    let blocks = format!("{BRICKS_BLOCKS}{shifted}");
    let flat = format!("{}{shifted}", bricks_flat());
    assert_eq!(ir(&blocks), ir(&flat));
    // The same through the explicit output and through a field builtin.
    let explicit = format!(
        "{BRICKS_BLOCKS}let shifted = mask.m.at(uv + vec2(0.5 / cols, 0.0))\nout shifted = shifted\n"
    );
    assert_eq!(ir(&explicit), ir(&flat));
    let inline = format!(
        "{}let shifted = fill(shape, soft=0.004).at(uv + vec2(0.5 / cols, 0.0))\nout shifted = shifted\n",
        bricks_flat()
    );
    assert_eq!(ir(&blocks), ir(&inline));
    // `at` really moves the coordinate: the program differs from an unshifted one.
    let unshifted = format!("{BRICKS_BLOCKS}let shifted = mask\nout shifted = shifted\n");
    assert_ne!(ir(&blocks), ir(&unshifted));
}

#[test]
fn block_outputs_are_lowered_once_per_coordinate() {
    // Using an output many times adds nothing over using it once.
    let pre = "block n(f: int = 4) -> v {\n    fbm(uv, freq=f, octaves=6)\n}\n";
    let once = format!("{pre}out o = n * 2");
    let many = format!("{pre}let a = n + n.v\nout o = a - n + n * 2 - n.v");
    let count = |s: &str| clean(s).program.unwrap().to_string().lines().count();
    // `a - n + n * 2 - n.v` = `n * 2` algebraically, but the IR does not
    // simplify algebra; it must only not re-emit the fbm.
    assert!(
        count(&many) < count(&once) + 10,
        "{} vs {}",
        count(&many),
        count(&once)
    );
}

// ---- formatting (#6) ----

#[test]
fn worked_examples_are_formatted_and_fmt_keeps_their_ir() {
    let fmt = |s: &str| isoline_lang::fmt::format(s).unwrap();
    for src in [BRICKS_BLOCKS, TERRAIN] {
        let canon = fmt(src);
        assert_eq!(fmt(&canon), canon, "not idempotent:\n{canon}");
        assert_eq!(ir(src), ir(&canon));
        // Collapse all indentation and extra spaces: fmt restores the canonical
        // text, and the program is unchanged.
        let messy: String = src
            .lines()
            .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ") + "\n")
            .collect();
        assert_eq!(fmt(&messy), canon, "\n{messy}");
        assert_eq!(ir(&messy), ir(&canon));
    }
    // The bricks example is already canonical.
    assert_eq!(fmt(BRICKS_BLOCKS), BRICKS_BLOCKS);
}

// ---- the block-form example (#7) ----

#[test]
fn bricks_blocks_example_lowers_like_bricks() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/bricks_blocks.isoline");
    let src = std::fs::read_to_string(path).unwrap();
    assert_eq!(ir(&src), ir(&bricks_flat()));
    // Every top-level node carries a canvas position, except `set`.
    let f = isoline_lang::parser::parse(&src).file;
    for s in f.stmts.iter().filter(|s| s.kind.keyword() != "set") {
        assert!(s.attr("pos").is_some(), "`{}` has no #[pos]", s.name.name);
    }
}

/// Thumbnails (#14): block outputs lowered as a second program share the
/// compile and never change the main program.
#[test]
fn extra_outputs_leave_the_main_program_unchanged() {
    use isoline_lang::{ExtraOutput, ExtraTarget, compile_with_extra_outputs};
    let src = BRICKS_BLOCKS;
    let main = clean(src);
    let pick = |blocks: &[isoline_lang::BlockInfo]| {
        blocks
            .iter()
            .map(|b| ExtraOutput {
                name: b.name.clone(),
                target: ExtraTarget::BlockOutput {
                    block: b.name.clone(),
                    output: b.outputs[0].name.clone(),
                },
            })
            .chain([ExtraOutput {
                name: "nope".into(),
                target: ExtraTarget::BlockOutput {
                    block: "shape".into(),
                    output: "missing".into(),
                },
            }])
            .collect()
    };
    let (c, extra) = compile_with_extra_outputs(src, &opts(), (8, 8), pick);
    assert_eq!(c.program, main.program);
    assert_eq!(c.outputs, main.outputs);
    assert!(c.diagnostics.is_empty());
    let extra = extra.expect("an extra program");
    // The GPU's thumbnail program loads `gap` and `soft` from uniform slots
    // instead of folding them, so its structure differs; it has the same
    // outputs and computes the same values, bit for bit.
    let (p, g) = (&extra.program.main, &extra.gpu_program.main);
    let sig = |p: &isoline_core::Program| -> Vec<(String, Type)> {
        p.outputs.iter().map(|o| (o.name.clone(), o.ty)).collect()
    };
    assert_eq!(sig(g), sig(p));
    assert!(p.uniforms.is_empty() && !g.uniforms.is_empty(), "{g}");
    for (u, v) in [(0.1, 0.2), (0.37, 0.81), (0.9, 0.55)] {
        let bits = |p: &isoline_core::Program| -> Vec<Vec<u32>> {
            let vals = p.eval_at(u, v);
            vals.iter()
                .map(|o| o.iter().map(|x| x.to_bits()).collect())
                .collect()
        };
        assert_eq!(bits(g), bits(p), "at ({u}, {v})");
    }
    // Thumbnails leave the main GPU program alone too.
    assert_eq!(c.gpu_program, main.gpu_program);
    assert_eq!(
        sig(c.gpu_program.as_ref().unwrap()),
        sig(main.program.as_ref().unwrap())
    );
    let got: Vec<_> = extra
        .program
        .main
        .outputs
        .iter()
        .map(|o| (o.name.as_str(), o.ty))
        .collect();
    assert_eq!(got, [("shape", Type::Sdf), ("mask", Type::Float)]);

    // Nothing selected, or errors: no extra program, same main result.
    let (c, extra) = compile_with_extra_outputs(src, &opts(), (8, 8), |_| Vec::new());
    assert!(extra.is_none());
    assert_eq!(c.program, main.program);
    let broken = format!("{src}\nout bad = nope\n");
    let (c, extra) = compile_with_extra_outputs(&broken, &opts(), (8, 8), pick);
    assert!(c.has_errors() && extra.is_none());
}

/// Thumbnails of plain lets, params and outs (#86): each extra output
/// computes what the item computes, the main program is unchanged, and an
/// unknown name is skipped.
#[test]
fn extra_outputs_of_lets_params_and_outs() {
    use isoline_lang::{ExtraOutput, ExtraTarget, compile_with_extra_outputs};
    let src = "param tint: color = #ff8040\nparam k = 0.25 in 0.0..1.0\nparam n: int = 3 in 1..8\nparam off: vec2 = vec2(0.5, -0.25) in -1.0..1.0\nlet wave = uv.x * k + 0.5\nlet both = uv + off\nout height = wave * 2.0\nout albedo = tint * wave\n";
    let main = clean(src);
    let x = |name: &str, target| ExtraOutput {
        name: name.into(),
        target,
    };
    let pick = |_: &[isoline_lang::BlockInfo]| {
        vec![
            x("wave", ExtraTarget::Let("wave".into())),
            x("both", ExtraTarget::Let("both".into())),
            x("tint", ExtraTarget::Param("tint".into())),
            x("off", ExtraTarget::Param("off".into())),
            x("n", ExtraTarget::Param("n".into())),
            x("albedo", ExtraTarget::Out("albedo".into())),
            x("height", ExtraTarget::Out("height".into())),
            x("gone", ExtraTarget::Let("missing".into())),
            x("gone2", ExtraTarget::Param("height".into())),
            x("gone3", ExtraTarget::Out("wave".into())),
        ]
    };
    let (c, extra) = compile_with_extra_outputs(src, &opts(), (8, 8), pick);
    assert!(c.diagnostics.is_empty(), "{:?}", c.diagnostics);
    assert_eq!(c.program, main.program);
    assert_eq!(c.gpu_program, main.gpu_program);
    let extra = extra.expect("an extra program");
    for p in [&extra.program.main, &extra.gpu_program.main] {
        let sig: Vec<_> = p.outputs.iter().map(|o| (o.name.as_str(), o.ty)).collect();
        assert_eq!(
            sig,
            [
                ("wave", Type::Float),
                ("both", Type::Vec2),
                ("tint", Type::Color),
                ("off", Type::Vec2),
                ("n", Type::Float),
                ("albedo", Type::Color),
                ("height", Type::Float),
            ]
        );
    }
    // The same values as the item, on both programs.
    let at = |p: &isoline_core::Program, u, v| p.eval_at(u, v);
    let mp = main.program.as_ref().unwrap();
    let idx = |name: &str| mp.outputs.iter().position(|o| o.name == name).unwrap();
    for (u, v) in [(0.1, 0.2), (0.75, 0.4)] {
        for p in [&extra.program.main, &extra.gpu_program.main] {
            let e = at(p, u, v);
            let m = at(mp, u, v);
            assert!((e[0][0] - (u * 0.25 + 0.5)).abs() < 1e-6, "wave");
            assert!((e[1][0] - (u + 0.5)).abs() < 1e-6 && (e[1][1] - (v - 0.25)).abs() < 1e-6);
            assert_eq!(e[2][3], 1.0, "an opaque colour");
            assert_eq!(e[3], vec![0.5, -0.25]);
            assert_eq!(e[4], vec![3.0], "an int param shows as a float");
            assert_eq!(e[5], m[idx("albedo")]);
            assert_eq!(e[6], m[idx("height")]);
        }
    }
}
