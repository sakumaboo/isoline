//! User functions (`fn`, docs/DESIGN.md §5.8): parsing, the closed scope,
//! calls (positional, named, pipe, method), inlining to identical IR, per-call
//! constness, every new diagnostic and the existing ones extended to `fn`s,
//! and formatting.

use isoline_lang::ast::{StmtKind, TailKind};
use isoline_lang::{Compiled, Diagnostic, Options, compile, fmt, parser, render};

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

fn ir(src: &str) -> String {
    clean(src).program.unwrap().to_string()
}

fn primary<'a>(src: &'a str, d: &Diagnostic) -> &'a str {
    &src[d.primary.as_ref().unwrap().span.range()]
}

fn label(d: &Diagnostic) -> &str {
    &d.primary.as_ref().unwrap().message
}

/// The issue's example (#68).
const RINGS: &str = "#[doc(\"A ring of radius r and half-width w\")]
fn ring(p: vec2, r: float, w: float = 0.01) -> sdf = circle(p, r) |> onion(w)

fn tile(p: vec2, n: int) -> vec2 {
    let q = fract(p * n)
    q - 0.5
}

let rings = ring(tile(uv, 4), 0.3) |> fill
out o = rings
";

// ---- parsing -----------------------------------------------------------------

#[test]
fn parses_both_forms() {
    let p = parser::parse(RINGS);
    assert!(p.diagnostics.is_empty(), "{:?}", p.diagnostics);
    let f = &p.file;
    let kinds: Vec<StmtKind> = f.stmts.iter().map(|s| s.kind).collect();
    assert_eq!(
        kinds,
        [StmtKind::Fn, StmtKind::Fn, StmtKind::Let, StmtKind::Out]
    );
    let ring = &f.stmts[0];
    let d = ring.func.as_deref().unwrap();
    assert!(ring.block.is_none());
    assert_eq!(ring.attr("doc").map(|a| a.args.len()), Some(1));
    assert_eq!(d.params.len(), 3);
    assert_eq!(d.params[0].ty.as_ref().unwrap().name, "vec2");
    assert!(d.params[2].default.is_some() && d.params[1].default.is_none());
    assert_eq!(d.ret.name, "sdf");
    assert!(d.body.is_none() && d.lets.is_empty());
    assert!(matches!(d.tail.kind, TailKind::Expr(_)));
    assert_eq!(&RINGS[d.tail.span.range()], "circle(p, r) |> onion(w)");
    assert_eq!(
        &RINGS[d.header.range()],
        "fn ring(p: vec2, r: float, w: float = 0.01) -> sdf"
    );
    assert_eq!(
        d.signature("ring", RINGS),
        "fn ring(p: vec2, r: float, w: float = 0.01) -> sdf"
    );
    assert!(RINGS[ring.span.range()].ends_with("onion(w)"));

    let tile = &f.stmts[1];
    let d = tile.func.as_deref().unwrap();
    assert_eq!(&RINGS[d.body.unwrap().range()][..1], "{");
    assert_eq!(d.lets.len(), 1);
    assert_eq!(&RINGS[d.tail.span.range()], "q - 0.5");
    assert!(RINGS[tile.span.range()].ends_with('}'));
}

#[test]
fn parse_errors() {
    let p = parser::parse("fn f(p: vec2) = p\nout o = 1");
    let d = &p.diagnostics[0];
    assert_eq!(d.code, "E0101");
    assert!(d.message.starts_with("expected `->`"), "{}", d.message);
    assert!(d.notes.iter().any(|n| n.contains("result type")));
    // Recovery resumes at the next statement.
    assert_eq!(p.file.stmts.len(), 1);
    assert_eq!(p.file.errors[0].kind, Some(StmtKind::Fn));
    assert_eq!(p.file.errors[0].name.as_ref().unwrap().name, "f");

    let p = parser::parse("fn f(p: vec2) -> float p.x\nout o = 1");
    assert!(p.diagnostics[0].message.starts_with("expected `=` or `{`"));
    assert_eq!(p.file.stmts.len(), 1);

    // E0103 names the fn and its result.
    let p = parser::parse("fn f(p: vec2) -> float {\n    let a = p.x\n}\nout o = 1");
    assert_eq!(p.diagnostics[0].code, "E0103");
    assert_eq!(p.diagnostics[0].message, "fn `f` has no result expression");
    assert_eq!(p.file.stmts.len(), 2);

    // Statements other than `let` in a fn body.
    let p = parser::parse("fn f(p: vec2) -> float {\n    out x = 1\n    p.x\n}\nout o = 1");
    assert_eq!(p.diagnostics[0].code, "E0101");
    assert!(
        p.diagnostics[0]
            .message
            .starts_with("expected `let` or the fn's result expression")
    );
    // A missing `}` before the next statement still recovers it.
    let p = parser::parse("fn f(p: vec2) -> float {\n    p.x\nout o = 1");
    assert_eq!(p.diagnostics[0].code, "E0101");
    assert!(p.file.stmts.iter().any(|s| s.kind == StmtKind::Out));
}

#[test]
fn fn_is_a_statement_keyword() {
    // A broken line ends at a `fn` that starts the next line.
    let p = parser::parse("let a = (1 +\nfn f(x: float) -> float = x\nout o = f(2)");
    assert_eq!(p.diagnostics.len(), 1);
    assert_eq!(p.file.stmts.len(), 2);
}

// ---- checking and lowering --------------------------------------------------

#[test]
fn the_issue_example_compiles() {
    let r = clean(RINGS);
    assert_eq!(r.outputs[0].0, "o");
}

#[test]
fn a_call_lowers_to_the_hand_inlined_ir() {
    let pairs = [
        (
            "fn ring(p: vec2, r: float, w: float = 0.01) -> sdf = circle(p, r) |> onion(w)\nout o = ring(uv - 0.5, 0.3) |> fill",
            "out o = circle(uv - 0.5, 0.3) |> onion(0.01) |> fill",
        ),
        // Block body, int parameter, pipe and method forms, named arguments.
        (
            "fn tile(p: vec2, n: int) -> vec2 {\n    let q = fract(p * n)\n    q - 0.5\n}\nout o = uv |> tile(n=4) |> length",
            "out o = length(fract(uv * 4) - 0.5)",
        ),
        (
            "fn tile(p: vec2, n: int) -> vec2 {\n    let q = fract(p * n)\n    q - 0.5\n}\nout o = uv.tile(4).x",
            "let q = fract(uv * 4)\nout o = (q - 0.5).x",
        ),
        // A fn calling an earlier fn, and a default that uses `uv`.
        (
            "fn ring(p: vec2, r: float) -> sdf = circle(p, r) |> onion(0.01)\nfn rings(r: float, p: vec2 = uv) -> float = ring(p - 0.5, r) |> fill\nout o = rings(0.3)",
            "out o = circle(uv - 0.5, 0.3) |> onion(0.01) |> fill",
        ),
        // `at()` re-evaluates the whole call, arguments included.
        (
            "fn n(p: vec2, f: int) -> float = perlin(p, freq=f)\nlet h = n(uv * 2, 4)\nout o = h.at(uv + 0.25)",
            "let h = perlin(uv * 2, freq=4)\nout o = h.at(uv + 0.25)",
        ),
        // Constness flows through parameters: `octaves` needs a constant.
        (
            "fn ridges(p: vec2, o: int) -> float = fbm(p, freq=4, octaves=o)\nout o = ridges(uv, 3)",
            "out o = fbm(uv, freq=4, octaves=3)",
        ),
        // A fn called from a block body.
        (
            "fn ring(p: vec2, r: float) -> sdf = circle(p, r) |> onion(0.01)\nblock m(r: float = 0.3) -> v: float {\n    ring(uv - 0.5, r) |> fill\n}\nout o = m",
            "out o = circle(uv - 0.5, 0.3) |> onion(0.01) |> fill",
        ),
    ];
    for (with_fn, inlined) in pairs {
        assert_eq!(ir(with_fn), ir(inlined), "\n{with_fn}\n---\n{inlined}");
    }
}

#[test]
fn the_rings_example_matches_its_inlined_form() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let src = std::fs::read_to_string(root.join("examples/rings.isoline")).unwrap();
    let inlined = "param count: int = 4 in 1..8
param radius = 0.32 in 0.1..0.45

let cell   = fract(uv * count) - 0.5
let outer  = onion(circle(cell, radius), 0.07)
let inner  = onion(circle(cell, radius * 0.55), 0.04)
let shape  = smooth_union(outer, inner, k=0.02)
let ripple = (fbm(uv, freq=8, octaves=3) - 0.5) * 0.03

out mask   = shape + ripple |> fill(soft=0.004)
out sdf    = shape
out albedo = mix(#1d2b53, #ffa300, shape + ripple |> fill(soft=0.004))
";
    assert_eq!(ir(&src), ir(inlined));
}

#[test]
fn params_may_call_functions() {
    let r = clean("fn half(x: float) -> float = x * 0.5\nparam p = half(4.0)\nout o = uv.x * p");
    assert_eq!(r.params[0].value, vec![2.0]);
}

#[test]
fn parameters_shadow_top_level_names() {
    clean("param r = 0.2\nfn f(r: float) -> float = r * 2\nout o = f(r)");
    // A parameter may share a fn's name; calls still reach the fn.
    clean("fn g(x: float) -> float = x\nfn f(g: float) -> float = g(g) * 2\nout o = f(1)");
}

// ---- new diagnostics --------------------------------------------------------

#[test]
fn e0221_parameter_without_a_type() {
    let src = "fn f(p, r: float) -> float = r\nout o = 1";
    let d = one(src);
    assert_eq!(d.code, "E0221");
    assert_eq!(d.message, "parameter `p` of fn `f` needs a type");
    assert_eq!(primary(src, &d), "p");
    assert_eq!(label(&d), "add `: TYPE`");
}

#[test]
fn e0222_fn_named_like_a_builtin() {
    let src = "fn circle(p: vec2) -> float = p.x\nout o = circle(uv, 0.2)";
    let d = one(src);
    assert_eq!(d.code, "E0222");
    assert_eq!(
        d.message,
        "`circle` is a builtin; a fn cannot take its name"
    );
    assert_eq!(primary(src, &d), "circle");
}

#[test]
fn e0223_recursion() {
    let src = "fn f(x: float) -> float = f(x - 1)\nout o = f(1)";
    let d = one(src);
    assert_eq!(d.code, "E0223");
    assert_eq!(d.message, "fn `f` cannot call itself");
    assert_eq!(label(&d), "recursive call");
    assert_eq!(&src[d.primary.as_ref().unwrap().span.range()], "f");
}

#[test]
fn e0224_named_tail() {
    let src = "fn f(x: float) -> float {\n    (a: x)\n}\nout o = f(1)";
    let d = one(src);
    assert_eq!(d.code, "E0224");
    assert_eq!(d.message, "fn `f` returns one value");
    assert_eq!(primary(src, &d), "(a: x)");
}

// ---- existing diagnostics, extended -----------------------------------------

#[test]
fn e0201_a_later_fn() {
    let src = "out o = g(1)\nfn g(x: float) -> float = x";
    let d = one(src);
    assert_eq!(d.code, "E0201");
    assert_eq!(d.message, "`g` is used before it is defined");
    // Also inside another fn.
    assert_eq!(
        codes("fn f(x: float) -> float = g(x)\nfn g(x: float) -> float = x\nout o = f(1)"),
        ["E0201"]
    );
}

#[test]
fn e0214_top_level_names_are_not_visible() {
    let src = "param gap = 0.1\nfn f(x: float) -> float = x + gap\nout o = f(1)";
    let d = one(src);
    assert_eq!(d.code, "E0214");
    assert_eq!(d.message, "`gap` is not visible inside fn `f`");
    assert!(
        d.notes
            .iter()
            .any(|n| n == "add a parameter: `fn f(…, gap: TYPE)`")
    );
    // In a default too.
    assert_eq!(
        codes("param gap = 0.1\nfn f(x: float = gap) -> float = x\nout o = f()"),
        ["E0214"]
    );
    // A default may use earlier parameters.
    clean("fn f(a: float, b: float = a * 2) -> float = a + b\nout o = f(1)");
}

#[test]
fn e0211_a_fn_is_not_a_value() {
    let src = "fn f(x: float) -> float = x\nout o = f";
    let d = one(src);
    assert_eq!(d.code, "E0211");
    assert_eq!(d.message, "`f` is a function, not a value");
    // Inside a block body (closed scope) as well.
    assert_eq!(
        codes(
            "fn f(x: float) -> float = x\nblock b(v: float = 1.0) -> o {\n    f + v\n}\nout o = b"
        ),
        ["E0211"]
    );
}

#[test]
fn e0207_names() {
    assert_eq!(
        codes("let f = 1\nfn f(x: float) -> float = x\nout o = f"),
        ["E0207"]
    );
    assert_eq!(codes("fn uv(x: float) -> float = x\nout o = 1"), ["E0207"]);
    // A parameter named like a builtin, a body `let` repeating a parameter.
    assert_eq!(
        codes("fn f(fbm: float) -> float = fbm\nout o = f(1)"),
        ["E0207"]
    );
    assert_eq!(
        codes("fn f(x: float) -> float {\n    let x = 2\n    x\n}\nout o = f(1)"),
        ["E0207"]
    );
}

#[test]
fn e0219_repeated_parameter() {
    let src = "fn f(x: float, x: float) -> float = x\nout o = f(1, 2)";
    let d = one(src);
    assert_eq!(d.code, "E0219");
    assert_eq!(d.message, "`x` is declared twice in fn `f`");
}

#[test]
fn e0218_block_output_named_like_a_fn() {
    let src = "fn ring(p: vec2) -> float = p.x\nblock b() -> ring {\n    1.0\n}\nout o = b";
    let d = one(src);
    assert_eq!(d.code, "E0218");
    assert!(d.notes[0].contains("call to the fn `ring`"));
}

#[test]
fn e0213_unknown_types() {
    assert_eq!(codes("fn f(x: flaot) -> float = 1\nout o = 1"), ["E0213"]);
    assert_eq!(codes("fn f(x: float) -> num = x\nout o = 1"), ["E0213"]);
}

#[test]
fn e0301_types() {
    // The result against the return type.
    let src = "fn f(p: vec2) -> float = p\nout o = f(uv)";
    let d = one(src);
    assert_eq!(d.code, "E0301");
    assert_eq!(d.message, "expected `float`, found `vec2`");
    assert_eq!(
        d.secondary[0].message,
        "expected because of this annotation"
    );
    // An argument against its parameter.
    let src = "fn f(x: float) -> float = x\nout o = f(uv)";
    let d = one(src);
    assert_eq!(d.code, "E0301");
    assert_eq!(d.message, "expected `float` for `x` of `f`, found `vec2`");
    assert_eq!(primary(src, &d), "uv");
    assert_eq!(d.secondary[0].message, "parameter declared here");
    // A default against its parameter.
    assert_eq!(
        codes("fn f(x: float = uv) -> float = x\nout o = f()"),
        ["E0301"]
    );
    // One implicit step: a float splats into a vec2, an sdf passes as a float.
    clean("fn f(p: vec2, d: float) -> float = p.x + d\nout o = f(0.5, circle(uv, 0.2))");
    // An int parameter takes only an int.
    assert_eq!(
        codes("fn f(n: int) -> float = n\nout o = f(1.5)"),
        ["E0301"]
    );
}

#[test]
fn argument_binding_diagnostics() {
    let f = "fn f(a: float, b: float = 1) -> float = a + b\n";
    assert_eq!(codes(&format!("{f}out o = f()")), ["E0204"]);
    assert_eq!(codes(&format!("{f}out o = f(1, c=2)")), ["E0203"]);
    assert_eq!(codes(&format!("{f}out o = f(1, 2, 3)")), ["E0206"]);
    assert_eq!(codes(&format!("{f}out o = f(a=1, 2)")), ["E0210"]);
    assert_eq!(codes(&format!("{f}out o = f(1, a=2)")), ["E0205"]);
    assert_eq!(codes(&format!("{f}out o = f([0: 1, 1: 2])")), ["E0306"]);
    let d = one(&format!("{f}out o = f(1, bb=2)"));
    assert_eq!(label(&d), "did you mean `b`?");
    let d = one(&format!("{f}out o = f()"));
    assert_eq!(d.message, "missing argument `a` for `f`");
    assert_eq!(
        d.notes[0],
        "signature: fn f(a: float, b: float = 1) -> float"
    );
    // Named arguments in any order.
    clean(&format!("{f}out o = f(b=2, a=1)"));
}

#[test]
fn constness_is_checked_per_call() {
    let f = "fn r(p: vec2, o: int) -> float = fbm(p, freq=4, octaves=o)\n";
    // Clean at the definition; every constant call is fine.
    clean(&format!("{f}out a = r(uv, 2)\nout b = r(uv, 5)"));
    // A call that passes something that is not a constant float to `freq`.
    let src = "fn n(p: vec2, f: float) -> float = perlin(p, freq=f)\nout o = n(uv, uv.x * 4)";
    let d = one(src);
    assert_eq!(d.code, "E0303");
    assert_eq!(primary(src, &d), "f");
    assert_eq!(d.secondary.last().unwrap().message, "in this call to `n`");
    assert_eq!(
        &src[d.secondary.last().unwrap().span.range()],
        "n(uv, uv.x * 4)"
    );
    // A constant that is not an integer, from one call only.
    let src = "fn r(p: vec2, o: float) -> float = fbm(p, octaves=o)\nout a = r(uv, 3)\nout b = r(uv, 2.5)";
    let d = one(src);
    assert_eq!(d.code, "E0304");
    assert_eq!(&src[d.secondary.last().unwrap().span.range()], "r(uv, 2.5)");
}

#[test]
fn a_broken_fn_is_reported_once() {
    // The definition's error only; its calls are silently errors.
    let src = "fn f(x: float) -> float = x + nope\nout a = f(1)\nout b = f(2)";
    assert_eq!(codes(src), ["E0201"]);
    // Errors in a call's arguments are still reported.
    assert_eq!(
        codes("fn f(x: float) -> float = x + nope\nout a = f(oops)"),
        ["E0201", "E0201"]
    );
}

#[test]
fn unknown_names_in_a_body_suggest_parameters() {
    let src = "fn f(radius: float) -> float = radus * 2\nout o = f(1)";
    let d = one(src);
    assert_eq!(d.code, "E0201");
    assert_eq!(label(&d), "did you mean `radius`?");
}

// ---- formatting -------------------------------------------------------------

fn fmt(s: &str) -> String {
    fmt::format(s).unwrap()
}

#[test]
fn fmt_is_idempotent_and_keeps_the_ir() {
    let samples = [
        RINGS.to_string(),
        "fn  ring( p:vec2,r:float ,w:float=0.01 )->sdf=circle(p,r)|>onion(w)\nlet a=1\nlet bb=ring(uv,0.3)\nout o=bb+a\n".to_string(),
        "fn tile(p: vec2, n: int) -> vec2 {\n\n    let q=fract(p*n) // local\n\n\n    q-0.5\n}\nout o = tile(uv, 2).x\n".to_string(),
        "fn very_long_function_name(position: vec2, radius: float, width: float = 0.01) -> sdf = circle(position, radius) |> round(width) |> onion(0.01)\nout o = very_long_function_name(uv, 0.2)\n".to_string(),
        "fn f(x: float) -> float = x // trailing\nfn g(x: float) -> float = f( // inside\n  x)\nout o = g(1)\n".to_string(),
    ];
    for src in samples {
        let once = fmt(&src);
        assert_eq!(fmt(&once), once, "not idempotent:\n{once}");
        assert_eq!(ir(&src), ir(&once), "formatting changed the IR:\n{once}");
    }
}

#[test]
fn fmt_layout() {
    assert_eq!(
        fmt(
            "fn  ring( p:vec2,r:float ,w:float=0.01 )->sdf=circle(p,r)|>onion(w)\nlet a=1\nlet bb=2\n"
        ),
        "fn ring(p: vec2, r: float, w: float = 0.01) -> sdf = circle(p, r) |> onion(w)\nlet a  = 1\nlet bb = 2\n"
    );
    // Consecutive one-line fns stay together; a braced one is set off.
    assert_eq!(
        fmt(
            "fn a(x: float) -> float = x\nfn b(x: float) -> float = x\nfn c(x: float) -> float {\nx\n}\nout o = c(1)\n"
        ),
        "fn a(x: float) -> float = x\nfn b(x: float) -> float = x\n\nfn c(x: float) -> float {\n    x\n}\n\nout o = c(1)\n"
    );
    // Long: parameters one per line, then the result with its chain broken.
    let long = fmt(
        "fn very_long_function_name(position: vec2, radius: float, width: float = 0.01) -> sdf = circle(position, radius) |> round(width) |> onion(0.01)\n",
    );
    assert_eq!(
        long,
        "fn very_long_function_name(\n    position: vec2,\n    radius: float,\n    width: float = 0.01,\n) -> sdf = circle(position, radius) |> round(width) |> onion(0.01)\n"
    );
    // Attributes go on their own line; a comment inside keeps the fn verbatim.
    assert_eq!(
        fmt("#[doc(\"x\")] fn f(x:float)->float=x\n"),
        "#[doc(\"x\")]\nfn f(x: float) -> float = x\n"
    );
    let verbatim = "fn g(x: float) -> float = f( // inside\n  x)\n";
    assert_eq!(fmt(verbatim), verbatim);
}

#[test]
fn fns_cannot_take_the_shape_builtins_names() {
    for name in ["ellipse", "arc", "bezier", "star", "heart", "scatter"] {
        let src = format!("fn {name}(p: vec2) -> float = p.x\nout o = 1");
        assert_eq!(codes(&src), ["E0222"], "{name}");
    }
}

#[test]
fn scatter_takes_a_fn_built_sdf_as_its_shape() {
    // The shape is a field re-evaluated per copy with `uv` rebound: the
    // inlined argument lets follow, as if written out by hand.
    let pairs = [
        (
            "fn ring(p: vec2, r: float, w: float = 0.005) -> sdf = circle(p, r) |> onion(w)\nout o = ring(uv, 0.03) |> scatter(density=6, jitter=0.7) |> fill",
            "out o = circle(uv, 0.03) |> onion(0.005) |> scatter(density=6, jitter=0.7) |> fill",
        ),
        (
            "fn petal(p: vec2, s: float) -> sdf {\n    let q = p * 2\n    star(q, s, 5, 0.4)\n}\nout o = scatter(petal(uv, 0.04), density=8, rotation=pi, seed=2)",
            "let q = uv * 2\nout o = scatter(star(q, 0.04, 5, 0.4), density=8, rotation=pi, seed=2)",
        ),
    ];
    for (with_fn, inlined) in pairs {
        clean(with_fn);
        assert_eq!(ir(with_fn), ir(inlined), "\n{with_fn}\n---\n{inlined}");
    }
    // A density parameter of the fn must still be constant at the call.
    let src = "fn dots(p: vec2, n: int) -> sdf = circle(p, 0.02) |> scatter(density=n)\nout o = dots(uv, 6) |> fill";
    clean(src);
}
