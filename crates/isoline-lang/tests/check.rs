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
