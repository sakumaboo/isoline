//! Checker and lowering tests: example graphs compile cleanly, and common
//! mistakes produce one precise diagnostic each.

use std::path::PathBuf;

use isoline_lang::{Options, compile, render};

fn examples_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples")
}

fn errors(src: &str) -> Vec<String> {
    let c = compile(src, &Options::default());
    c.diagnostics
        .iter()
        .map(|d| render(d, "t.isoline", src, false))
        .collect()
}

fn codes(src: &str) -> Vec<&'static str> {
    compile(src, &Options::default())
        .diagnostics
        .iter()
        .map(|d| d.code)
        .collect()
}

#[test]
fn examples_compile_without_diagnostics() {
    let mut n = 0;
    for entry in std::fs::read_dir(examples_dir()).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "isoline") {
            let src = std::fs::read_to_string(&path).unwrap();
            let c = compile(&src, &Options::default());
            let rendered: Vec<String> = c
                .diagnostics
                .iter()
                .map(|d| render(d, &path.display().to_string(), &src, false))
                .collect();
            assert!(
                c.diagnostics.is_empty(),
                "{}:\n{}",
                path.display(),
                rendered.join("\n")
            );
            let p = c.program.unwrap();
            assert!(!p.outputs.is_empty());
            n += 1;
        }
    }
    assert!(n >= 3);
}

#[test]
fn unknown_argument_suggests() {
    let e = errors("let w = fbm(uv, freq=4, octave=5)\nout o = w");
    assert_eq!(e.len(), 1);
    assert!(
        e[0].contains("error[E0203]: unknown argument `octave` for `fbm`"),
        "{}",
        e[0]
    );
    assert!(e[0].contains("did you mean `octaves`?"));
}

#[test]
fn unknown_names_and_functions() {
    assert_eq!(codes("out o = perlni(uv)"), ["E0202"]);
    assert_eq!(codes("let height = 1\nout o = heigth"), ["E0201"]);
    assert_eq!(codes("out o = perlin"), ["E0211"]);
    let e = errors("out o = b\nlet b = 1");
    assert!(e[0].contains("used before it is defined"));
}

#[test]
fn sdf_rules() {
    assert_eq!(
        codes("let a = circle(uv, 0.1)\nlet b = circle(uv, 0.2)\nout o = a + b"),
        ["E0302"]
    );
    // sdf + float stays sdf, so fill accepts it
    assert!(codes("let a = circle(uv - 0.5, 0.1)\nout o = (a + 0.01) |> fill").is_empty());
    // float -> sdf requires as_sdf
    let e = errors("out o = fill(uv.x)");
    assert!(e[0].contains("as_sdf"), "{}", e[0]);
    assert!(codes("out o = fill(as_sdf(uv.x - 0.5))").is_empty());
}

#[test]
fn types_and_constants() {
    assert_eq!(codes("out o = uv + vec3(1, 2, 3)"), ["E0301"]);
    assert_eq!(codes("out o = fbm(uv, octaves=uv.x)"), ["E0303"]);
    assert_eq!(codes("out o = fbm(uv, octaves=2.5)"), ["E0304"]);
    assert_eq!(codes("out o = perlin(uv, freq=uv.x * 4)"), ["E0303"]);
    assert!(codes("set tile = false\nout o = perlin(uv, freq=uv.x * 4)").is_empty());
    assert_eq!(codes("param p: int = 1.5\nout o = p"), ["E0304"]);
    assert_eq!(codes("param p = uv.x\nout o = p"), ["E0303"]);
    assert_eq!(codes("out o = uv.xyz"), ["E0305"]);
    assert_eq!(codes("out o = fbm(uv, basis=perlinn)"), ["E0212"]);
    assert_eq!(codes("set tiles = 1\nout o = uv.x"), ["E0208"]);
}

#[test]
fn freq_rounding_warns_once() {
    let c = compile(
        "let a = perlin(uv, freq=4.5)\nout x = a\nout y = a.at(uv * 2)",
        &Options::default(),
    );
    assert_eq!(c.diagnostics.len(), 1);
    assert_eq!(c.diagnostics[0].code, "W0001");
}

#[test]
fn redefinition_and_args() {
    assert_eq!(codes("let a = 1\nlet a = 2\nout o = a"), ["E0207"]);
    assert_eq!(codes("let uv = 1\nout o = uv.x"), ["E0207"]);
    assert_eq!(codes("out o = circle(uv, r=0.1, r=0.2)"), ["E0205"]);
    assert_eq!(codes("out o = circle(r=0.1, uv)"), ["E0210", "E0204"]);
    assert_eq!(codes("out o = circle()"), ["E0204"]);
    assert_eq!(codes("out o = circle(uv, 0.1, 3)"), ["E0206"]);
}

#[test]
fn param_overrides() {
    let opts = Options {
        params: vec![("scale".into(), 9.0)],
        ..Options::default()
    };
    let c = compile(
        "param scale: int = 6 in 1..32\nout o = perlin(uv, freq=scale)",
        &opts,
    );
    assert!(c.diagnostics.is_empty());
    assert_eq!(c.params[0].value, 9.0);
    assert_eq!(c.params[0].default, 6.0);
    let opts = Options {
        params: vec![("scael".into(), 9.0)],
        ..Options::default()
    };
    let c = compile(
        "param scale: int = 6\nout o = perlin(uv, freq=scale)",
        &opts,
    );
    assert_eq!(c.diagnostics[0].code, "E0209");
}

#[test]
fn overloaded_round() {
    let c = compile(
        "let s = circle(uv - 0.5, 0.2) |> round(0.05)\nout a = fill(s)\nout b = round(uv.x * 4)",
        &Options::default(),
    );
    assert!(c.diagnostics.is_empty(), "{:?}", c.diagnostics);
}

#[test]
fn cse_shares_work_between_outputs() {
    let one = compile("out a = fbm(uv, freq=4)", &Options::default())
        .program
        .unwrap();
    let two = compile(
        "let f = fbm(uv, freq=4)\nout a = f\nout b = f * 2",
        &Options::default(),
    )
    .program
    .unwrap();
    // The second output adds a constant and a multiply, nothing more.
    assert_eq!(two.ops.len(), one.ops.len() + 2);
}

#[test]
fn color_outputs_and_packing() {
    let c = compile("out c = #ff0000\nout p = pack(r=uv.x)", &Options::default());
    let p = c.program.unwrap();
    assert_eq!(p.outputs[0].ty, isoline_core::Type::Color);
    assert_eq!(p.outputs[1].regs.len(), 4);
    let v = p.eval_at(0.25, 0.5);
    assert_eq!(v[0], vec![1.0, 0.0, 0.0, 1.0]);
    assert_eq!(v[1], vec![0.25, 0.0, 0.0, 1.0]);
}

/// `examples/bricks.isoline` with editor attributes on every statement. Kept here,
/// not in `examples/`, because the golden tests bake every example.
const BRICKS_WITH_ATTRIBUTES: &str = r#"// bricks, as laid out on the node canvas
#[pos(40, 40)]
param rows: int = 8
#[pos(40, 120)] param cols: int = 4
#[pos(40, 200), doc("mortar width")]
param gap       = 0.03 in 0.0..0.1

#[collapsed]
set seed = 7

#[pos(320, 40), preview]
#[color(#ffb000)]
let b      = bricks(uv, rows=rows, cols=cols, offset=0.5, gap=gap) // sdf, per-brick local
#[pos(320, 160)]
let chip   = fbm(uv, freq=16, octaves=4) * 0.04
#[pos(560, 80),]
let shape  = (b + chip) |> round(0.01)
#[pos(800, 80)]
let mask   = shape |> fill(soft=0.004)
#[pos(-40, -8), doc("the \"final\" height")]
let height = mask * (0.85 + 0.15 * perlin(uv, freq=24))

#[pos(1040, 0)]
out height = height
#[pos(1040, 80)]
out normal = normal_from_height(height, strength=3.0)
#[pos(1040, 160)]
out albedo = gradient_map(height, [0.0: #2b1d14, 0.6: #8a4b2f, 1.0: #c47a52])
#[pos(1040, 240)]
out orm    = pack(r=1.0 - 0.3 * (1.0 - mask), g=mix(0.9, 0.6, mask), b=0.0)
"#;

#[test]
fn attributes_are_ignored_by_the_compiler() {
    let opts = Options {
        width: 32,
        height: 32,
        ..Options::default()
    };
    let plain = std::fs::read_to_string(examples_dir().join("bricks.isoline")).unwrap();
    let a = compile(&plain, &opts);
    let b = compile(BRICKS_WITH_ATTRIBUTES, &opts);
    assert!(b.diagnostics.is_empty(), "{:?}", b.diagnostics);
    assert_eq!(
        a.program.unwrap().to_string(),
        b.program.unwrap().to_string()
    );
    let n: usize = b.file.stmts.iter().map(|s| s.attrs.len()).sum();
    assert_eq!(n, 17);

    // Formatting keeps the attributes, is idempotent, and still compiles the same.
    let once = isoline_lang::fmt::format(BRICKS_WITH_ATTRIBUTES).unwrap();
    assert_eq!(isoline_lang::fmt::format(&once).unwrap(), once);
    assert!(once.contains("#[pos(40, 120)]\nparam cols: int = 4\n"));
    assert!(once.contains("#[pos(-40, -8), doc(\"the \\\"final\\\" height\")]\n"));
    let c = compile(&once, &opts);
    let names = |f: &isoline_lang::ast::File| -> Vec<Vec<String>> {
        f.stmts
            .iter()
            .map(|s| s.attrs.iter().map(|a| a.name.name.clone()).collect())
            .collect()
    };
    assert_eq!(names(&c.file), names(&b.file));
    assert_eq!(
        c.program.unwrap().to_string(),
        compile(&plain, &opts).program.unwrap().to_string()
    );
}

#[test]
fn let_types_are_reported_by_statement() {
    use isoline_core::Type;
    let src = "\
param k = 2
let a = fbm(uv, freq=k)
let p = uv * 2
let c: color = #ff0000
block b(x = a) -> y { x * 2 }
let s = circle(uv - 0.5, 0.3)
let bad = nope + 1
let m = b
out o = m
";
    let c = compile(src, &Options::default());
    assert_eq!(
        c.let_types,
        [
            (1, Type::Float),
            (2, Type::Vec2),
            (3, Type::Color),
            (5, Type::Sdf),
            (7, Type::Float),
        ],
        "a `let` with an error is left out"
    );
    // A parse error drops the checker, so nothing is typed.
    assert!(
        compile("let a = (1", &Options::default())
            .let_types
            .is_empty()
    );
}
