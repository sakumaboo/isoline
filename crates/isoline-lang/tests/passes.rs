//! The `pass` item (docs/design/passes.md): parsing, checking (one test per
//! diagnostic), lowering to the staged IR, and formatting. Baking passes is
//! tested in `isoline-cpu/tests/passes.rs`.

use std::path::PathBuf;

use isoline_core::{Addr, Op, PassKind, Program, Res, Staged};
use isoline_lang::ast::{ExprKind, StmtKind};
use isoline_lang::{
    Compiled, ExtraOutput, ExtraTarget, Options, compile, compile_with_extra_outputs, render,
};

fn opts(size: u32) -> Options {
    Options {
        width: size,
        height: size,
        ..Options::default()
    }
}

fn compiled(src: &str) -> Compiled {
    let c = compile(src, &opts(64));
    let errors: Vec<String> = c
        .diagnostics
        .iter()
        .filter(|d| d.is_error())
        .map(|d| render(d, "t.isoline", src, false))
        .collect();
    assert!(errors.is_empty(), "{src}\n{}", errors.join("\n"));
    c
}

fn staged(src: &str) -> Staged {
    compiled(src).staged.unwrap()
}

/// `(code, rendered)` for every diagnostic.
fn diags(src: &str) -> Vec<(&'static str, String)> {
    compile(src, &opts(64))
        .diagnostics
        .iter()
        .map(|d| (d.code, render(d, "t.isoline", src, false)))
        .collect()
}

/// The only diagnostic of `src`: its code and rendered text.
fn one(src: &str) -> (&'static str, String) {
    let d = diags(src);
    assert_eq!(d.len(), 1, "{src}: {d:#?}");
    d.into_iter().next().unwrap()
}

fn program(p: &isoline_core::Pass) -> &Program {
    let PassKind::Eval(prog) = &p.kind else {
        panic!("an eval pass")
    };
    prog
}

fn has(p: &Program, f: impl Fn(&Op) -> bool) -> bool {
    p.ops.iter().any(f)
}

fn is_load(op: &Op) -> bool {
    matches!(op, Op::Load { .. })
}

fn is_sample(op: &Op) -> bool {
    matches!(op, Op::Sample { .. })
}

const FIELD: &str = "fbm(uv, freq=4, octaves=3)";

// ---------------------------------------------------------------- parser

#[test]
fn parses_settings_in_source_order() {
    let src = "#[pos(1, 2)]\npass p: float = fbm(uv) with addr=clamp, res=512\nout o = p\n";
    let f = isoline_lang::parser::parse(src);
    assert!(f.diagnostics.is_empty(), "{:?}", f.diagnostics);
    let s = &f.file.stmts[0];
    assert_eq!(s.kind, StmtKind::Pass);
    assert_eq!(s.kind.keyword(), "pass");
    assert_eq!(s.name.name, "p");
    assert_eq!(s.ty.as_ref().unwrap().name, "float");
    assert_eq!(s.attrs[0].name.name, "pos");
    // `with` ends the value, as `in` ends a param's.
    assert!(matches!(&s.value.kind, ExprKind::Call { func, .. } if func.name == "fbm"));
    let p = s.pass.as_deref().unwrap();
    assert_eq!(&src[p.with.unwrap().range()], "with");
    let names: Vec<&str> = p.settings.iter().map(|s| s.name.name.as_str()).collect();
    assert_eq!(names, ["addr", "res"]);
    assert_eq!(&src[p.settings[0].span.range()], "addr=clamp");
    assert_eq!(
        &src[s.span.range()],
        "pass p: float = fbm(uv) with addr=clamp, res=512"
    );
    // Without settings: no `with`, and other items carry no settings.
    let f = isoline_lang::parser::parse("pass p = fbm(uv)\nlet q = p\n");
    let p = f.file.stmts[0].pass.as_deref().unwrap();
    assert!(p.with.is_none() && p.settings.is_empty());
    assert!(f.file.stmts[1].pass.is_none());
}

#[test]
fn pass_items_start_statements_for_recovery() {
    // A broken line before a pass item does not swallow it.
    let src = "let a = fbm(uv,\npass p = fbm(uv)\nout o = p\n";
    let f = isoline_lang::parser::parse(src);
    assert_eq!(f.diagnostics.len(), 1, "{:?}", f.diagnostics);
    let kinds: Vec<StmtKind> = f.file.stmts.iter().map(|s| s.kind).collect();
    assert_eq!(kinds, [StmtKind::Pass, StmtKind::Out]);
}

#[test]
fn with_is_only_for_pass_items() {
    let (code, text) = one("let h = fbm(uv) with res=512\nout o = h");
    assert_eq!(code, "E0101");
    assert!(text.contains("found `with`"), "{text}");
    assert!(text.contains("only allowed on `pass`"), "{text}");
}

#[test]
fn a_setting_needs_a_value() {
    let (code, text) = one("pass p = fbm(uv) with res\nout o = p");
    assert_eq!(code, "E0101");
    assert!(text.contains("expected `=`"), "{text}");
}

/// The first diagnostic of `src`: its code and rendered text.
fn first(src: &str) -> (&'static str, String) {
    diags(src).into_iter().next().expect("a diagnostic")
}

#[test]
fn pass_in_a_block_body_is_e0101() {
    // As for `param` or `out` there, recovery then skips to the next `let` or
    // the `}`, so the body also has no tail (E0103).
    let src = "block b(x: float = 1.0) -> m: float {\n    pass p = fbm(uv)\n    x\n}\nout o = b";
    let (code, text) = first(src);
    assert_eq!(code, "E0101");
    assert!(text.contains("found `pass`"), "{text}");
    assert!(text.contains("only `let`s"), "{text}");
}

#[test]
fn pass_in_a_fn_body_is_e0101() {
    let src = "fn f(x: float) -> float {\n    pass p = x\n    p\n}\nout o = f(1.0)";
    let (code, text) = first(src);
    assert_eq!(code, "E0101");
    assert!(text.contains("found `pass`"), "{text}");
}

// ---------------------------------------------------------------- checker

#[test]
fn defaults_are_auto_and_follow_tiling() {
    let s = staged(&format!("pass p = {FIELD}\nout o = p"));
    assert_eq!(s.passes.len(), 1);
    assert_eq!(s.passes[0].name, "p");
    assert_eq!(s.passes[0].res, Res::Auto);
    assert_eq!(s.passes[0].addr, Addr::Wrap);
    let s = staged(&format!("set tile = false\npass p = {FIELD}\nout o = p"));
    assert_eq!(s.passes[0].addr, Addr::Clamp);
    let s = staged(&format!(
        "set tile = false\npass p = {FIELD} with res=128, addr=wrap\nout o = p"
    ));
    assert_eq!(
        (s.passes[0].res, s.passes[0].addr),
        (Res::Fixed(128), Addr::Wrap)
    );
    let s = staged(&format!("pass p = {FIELD} with res=auto\nout o = p"));
    assert_eq!(s.passes[0].res, Res::Auto);
}

#[test]
fn res_may_use_params_which_become_structural() {
    let c = compiled(&format!(
        "param r: int = 32\nparam k = 0.5\npass p = {FIELD} * k with res=r * 2\nout o = p"
    ));
    assert!(c.diagnostics.is_empty(), "{:?}", c.diagnostics);
    assert_eq!(c.staged.as_ref().unwrap().passes[0].res, Res::Fixed(64));
    assert!(c.params[0].structural, "res is structural");
    assert!(!c.params[1].structural);
}

#[test]
fn unknown_setting_is_e0225() {
    let (code, text) = one(&format!("pass p = {FIELD} with rez=512\nout o = p"));
    assert_eq!(code, "E0225");
    assert!(
        text.contains("unknown setting `rez` for pass `p`"),
        "{text}"
    );
    assert!(text.contains("did you mean `res`?"), "{text}");
    let (code, text) = one(&format!("pass p = {FIELD} with filter=1\nout o = p"));
    assert_eq!(code, "E0225");
    assert!(text.contains("settings are `res` and `addr`"), "{text}");
}

#[test]
fn repeated_setting_is_e0226() {
    let (code, text) = one(&format!("pass p = {FIELD} with res=64, res=32\nout o = p"));
    assert_eq!(code, "E0226");
    assert!(text.contains("setting `res` is given twice"), "{text}");
}

#[test]
fn res_must_be_a_constant_int_in_range_e0309() {
    for (res, label) in [
        ("uv.x", "depends on `uv`"),
        ("64.0", "this is `float`"),
        ("vec2(64, 64)", "this is `vec2`"),
        ("8", "not in 16..=16384"),
        ("32768", "not in 16..=16384"),
        ("autoo", "unknown name"),
    ] {
        let d = diags(&format!("pass p = {FIELD} with res={res}\nout o = p"));
        let code = if res == "autoo" { "E0201" } else { "E0309" };
        assert_eq!(d.len(), 1, "{res}: {d:#?}");
        assert_eq!(d[0].0, code, "{res}");
        assert!(d[0].1.contains(label), "{res}: {}", d[0].1);
    }
    let (_, text) = one(&format!("pass p = {FIELD} with res=8\nout o = p"));
    assert!(text.contains("`res` = 8 is out of range"), "{text}");
}

#[test]
fn bad_addressing_is_e0310() {
    let (code, text) = one(&format!("pass p = {FIELD} with addr=clam\nout o = p"));
    assert_eq!(code, "E0310");
    assert!(text.contains("`addr` must be `wrap` or `clamp`"), "{text}");
    assert!(text.contains("did you mean `clamp`?"), "{text}");
    let (code, text) = one(&format!("pass p = {FIELD} with addr=1\nout o = p"));
    assert_eq!(code, "E0310");
    assert!(text.contains("`clamp` extends"), "{text}");
}

#[test]
fn clamp_in_a_tiled_graph_is_w0008() {
    let src = format!("pass p = {FIELD} with addr=clamp\nout o = p");
    let (code, text) = one(&src);
    assert_eq!(code, "W0008");
    assert!(
        text.contains("pass `p` uses clamp addressing in a tiled graph; the output may not tile"),
        "{text}"
    );
    // It still compiles, with clamp addressing.
    assert_eq!(staged(&src).passes[0].addr, Addr::Clamp);
    // Not a warning when the graph does not tile.
    let c = compiled(&format!("set tile = false\n{src}"));
    assert!(c.diagnostics.is_empty(), "{:?}", c.diagnostics);
}

#[test]
fn constant_pass_is_w0009_and_compiles_to_the_constant() {
    let src = "param k = 0.5\npass p = k * 2\nout o = p + uv.x";
    let (code, text) = one(src);
    assert_eq!(code, "W0009");
    assert!(text.contains("pass `p` is constant"), "{text}");
    assert!(text.contains("use `let p` instead"), "{text}");
    let c = compiled(src);
    let flat = compiled("param k = 0.5\nlet p = k * 2\nout o = p + uv.x");
    assert!(c.staged.as_ref().unwrap().is_single());
    assert_eq!(c.program, flat.program);
    assert_eq!(c.gpu_program, flat.gpu_program);
    // Constant without folding in the checker: found by lowering.
    let src = "pass p = perlin(vec2(0.3, 0.7), freq=4)\nout o = p + uv.x";
    let (code, text) = one(src);
    assert_eq!(code, "W0009");
    assert!(text.contains("pass `p` is constant"), "{text}");
    assert!(staged(src).is_single());
}

#[test]
fn stops_cannot_be_passed() {
    let (code, _) = one("pass p = [0: 0.0, 1: 1.0]\nout o = p");
    assert_eq!(code, "E0306");
}

#[test]
fn names_follow_the_let_rules() {
    let (code, _) = one(&format!("let p = 1.0\npass p = {FIELD}\nout o = p"));
    assert_eq!(code, "E0207");
    let (code, _) = one(&format!("out o = p\npass p = {FIELD}"));
    assert_eq!(code, "E0201");
    // A block body sees a pass only through an input.
    let src = format!("pass p = {FIELD}\nblock b() -> m: float {{\n    p\n}}\nout o = b");
    let (code, _) = one(&src);
    assert_eq!(code, "E0214");
}

#[test]
fn annotations_check_the_type() {
    let (code, _) = one("pass p: float = uv\nout o = p");
    assert_eq!(code, "E0301");
    let s = staged("pass p: color = rgb(uv.x, uv.y, 0.5)\nout o = p");
    assert_eq!(s.passes[0].channels, 4);
    let s = staged("pass p = circle(uv - 0.5, 0.3)\nout o = p");
    assert_eq!(s.passes[0].channels, 1);
    let s = staged("pass p = uv * 2\nout o = p");
    assert_eq!(s.passes[0].channels, 2);
}

#[test]
fn let_types_include_passes() {
    let c = compiled(&format!("pass p = {FIELD}\nout o = p"));
    assert_eq!(c.let_types, vec![(0, isoline_core::Type::Float)]);
}

// ---------------------------------------------------------------- lowering

#[test]
fn single_pass_files_lower_exactly_as_before() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let (mut n, mut staged) = (0, 0);
    for e in std::fs::read_dir(dir).unwrap() {
        let path = e.unwrap().path();
        if path.extension().is_none_or(|e| e != "isoline") {
            continue;
        }
        let c = compile(&std::fs::read_to_string(&path).unwrap(), &opts(64));
        let (s, g) = (c.staged.unwrap(), c.gpu_staged.unwrap());
        // Examples with passes (`examples/blur.isoline`) are staged; the
        // rest must lower to exactly one program, as before passes existed.
        if !s.is_single() {
            staged += 1;
            continue;
        }
        assert!(g.is_single(), "{}", path.display());
        assert_eq!(c.program.as_ref(), Some(&s.main));
        assert_eq!(c.gpu_program.as_ref(), Some(&g.main));
        assert_eq!(s.to_string(), s.main.to_string());
        n += 1;
    }
    assert!(n > 0 && staged > 0, "{n} single-stage, {staged} staged");
}

#[test]
fn reading_a_pass_at_uv_is_a_load_and_elsewhere_a_sample() {
    let s = staged(&format!(
        "pass p = {FIELD}\nout a = p\nout b = p.at(uv * 2)\nout c = p.at(uv + texel)"
    ));
    assert_eq!(s.validate(), Ok(()));
    let main = &s.main;
    assert_eq!(main.outputs.len(), 3);
    // `a`: an aligned read of an `auto` pass.
    assert!(is_load(&main.ops[main.outputs[0].regs[0] as usize]));
    // `b`, `c`: bilinear samples at another coordinate.
    for o in &main.outputs[1..] {
        assert!(is_sample(&main.ops[o.regs[0] as usize]), "{}", o.name);
    }
    // The field itself is computed in the pass, not in `main`.
    assert!(!has(main, |op| matches!(op, Op::Intr(..))), "{main}");
    assert!(has(program(&s.passes[0]), |op| matches!(op, Op::Intr(..))));
}

#[test]
fn a_fixed_grid_is_sampled_even_at_uv() {
    let s = staged(&format!("pass p = {FIELD} with res=256\nout o = p"));
    assert!(is_sample(&s.main.ops[s.main.outputs[0].regs[0] as usize]));
    assert!(!has(&s.main, is_load));
}

#[test]
fn vector_passes_read_every_channel() {
    let s = staged("pass p = uv * 2\nout o = p.yx\nout c = p.at(uv + 0.25).x");
    assert_eq!(s.passes[0].channels, 2);
    let loads: Vec<&Op> = s.main.ops.iter().filter(|o| is_load(o)).collect();
    assert_eq!(loads.len(), 2);
    let o = &s.main.outputs[0];
    assert_eq!(
        s.main.ops[o.regs[0] as usize],
        Op::Load { pass: 0, chan: 1 }
    );
}

#[test]
fn passes_chain_in_topological_order() {
    let s = staged(&format!(
        "pass a = {FIELD} with res=64\npass b = a.at(uv + 0.1) * 2\npass c = a + b\nout o = c"
    ));
    assert_eq!(s.validate(), Ok(()));
    let names: Vec<&str> = s.passes.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["a", "b", "c"]);
    assert_eq!(s.stage_reads(1), vec![0]);
    assert_eq!(s.stage_reads(2), vec![0, 1]);
    assert_eq!(s.stage_reads(3), vec![2]);
    // `c` is an `auto` stage: it samples the 64² `a` and loads the `auto` `b`.
    let c = program(&s.passes[2]);
    assert!(has(c, |op| matches!(op, Op::Sample { pass: 0, .. })));
    assert!(has(c, |op| matches!(op, Op::Load { pass: 1, .. })));
}

#[test]
fn unread_passes_are_dropped() {
    let s = staged(&format!("pass p = {FIELD}\npass q = p * 2\nout o = uv.x"));
    assert!(s.is_single());
    let s = staged(&format!("pass p = {FIELD}\npass q = p * 2\nout o = q"));
    assert_eq!(s.passes.len(), 2);
}

#[test]
fn identical_passes_are_one_pass() {
    let s = staged(&format!(
        "pass a = {FIELD}\npass b = {FIELD}\nout o = a + b\nout p = b"
    ));
    assert_eq!(s.passes.len(), 1);
    assert_eq!(s.passes[0].name, "a");
    // Another grid is another pass.
    let s = staged(&format!(
        "pass a = {FIELD}\npass b = {FIELD} with res=32\nout o = a + b"
    ));
    assert_eq!(s.passes.len(), 2);
}

#[test]
fn texel_inside_a_pass_is_the_pass_texel() {
    // `uv.x * 0` keeps the value varying (it is not folded).
    let s = staged("pass p = uv.x * 0 + texel.x with res=16\nout o = p + texel.x");
    let in_pass = program(&s.passes[0]).to_string();
    assert!(in_pass.contains("const 0.0625"), "{in_pass}");
    // The outputs keep the bake's texel (1/64).
    let main = s.main.to_string();
    assert!(main.contains("const 0.015625"), "{main}");
    assert!(!main.contains("const 0.0625"), "{main}");
    // An `auto` pass has the bake's texel.
    let s = staged("pass p = uv.x * 0 + texel.x\nout o = p");
    assert!(program(&s.passes[0]).to_string().contains("const 0.015625"));
}

#[test]
fn lets_are_lowered_per_stage() {
    // `t` reads `texel`, so it differs inside the 16² pass and in `main`.
    let s = staged("let t = uv.x + texel.x\npass p = t with res=16\nout o = p + t");
    assert!(program(&s.passes[0]).to_string().contains("const 0.0625"));
    assert!(s.main.to_string().contains("const 0.015625"));
}

#[test]
fn finite_differences_step_at_least_one_pass_texel() {
    let s = staged("pass p = fbm(uv) with res=16\nout n = normal_from_height(p)");
    // Taps one 16² texel apart, not one 64² texel.
    let main = s.main.to_string();
    assert!(main.contains("const 0.0625"), "{main}");
    assert!(!main.contains("const 0.015625"), "{main}");
    // Without passes the step is the bake's texel, as always.
    let plain = compiled("let p = fbm(uv)\nout n = normal_from_height(p)");
    assert!(
        plain
            .program
            .unwrap()
            .to_string()
            .contains("const 0.015625")
    );
}

#[test]
fn passes_reach_blocks_fns_and_at() {
    let src = format!(
        "fn twice(x: float) -> float = x.at(uv * 2)\n\
         pass p = {FIELD}\n\
         block b(h: float = p) -> m: float {{\n    h * 0.5\n}}\n\
         out a = b\nout c = twice(p)\nout d = b.at(uv + 0.5)"
    );
    let s = staged(&src);
    assert_eq!(s.passes.len(), 1);
    let o = |i: usize| s.main.ops[s.main.outputs[i].regs[0] as usize];
    assert!(matches!(o(0), Op::Bin(..)));
    assert!(is_sample(&o(1)));
    // The block re-evaluated at `uv + 0.5` samples the pass there.
    assert!(has(&s.main, is_load) && has(&s.main, is_sample));
    // A block graph and its flat form lower to the same staged IR.
    let flat = format!(
        "pass p = {FIELD}\nlet h = p\nlet m = h * 0.5\nout a = m\nout c = p.at(uv * 2)\nout d = (p.at(uv + 0.5)) * 0.5"
    );
    assert_eq!(s.to_string(), staged(&flat).to_string());
}

#[test]
fn uniform_programs_share_slots_across_stages() {
    let c = compiled(&format!(
        "param k = 0.25\npass p = {FIELD} * k with res=32\nout o = p + k"
    ));
    let g = c.gpu_staged.unwrap();
    assert_eq!(g.validate(), Ok(()));
    assert_eq!(g.passes.len(), 1);
    assert_eq!(g.main.uniforms, vec![0.25]);
    assert!(has(program(&g.passes[0]), |op| matches!(op, Op::Param(0))));
    assert!(has(&g.main, |op| matches!(op, Op::Param(0))));
    // The canonical program folds the param everywhere.
    let s = c.staged.unwrap();
    assert!(s.main.uniforms.is_empty() && program(&s.passes[0]).uniforms.is_empty());
}

#[test]
fn ir_text_has_a_header_per_pass() {
    let s = staged(&format!(
        "set tile = false\npass mask = {FIELD} with res=256\npass soft = mask * 2\nout o = soft"
    ));
    let text = s.to_string();
    assert!(
        text.starts_with("pass 0 · mask · 256² clamp · eval\n"),
        "{text}"
    );
    assert!(
        text.contains("pass 1 · soft · auto clamp · eval ← pass 0\n"),
        "{text}"
    );
    assert!(text.contains("\nmain\n"), "{text}");
}

#[test]
fn thumbnails_keep_block_outputs_that_read_a_pass() {
    let src = format!(
        "pass p = {FIELD}\nblock a(h: float = p) -> m: float {{\n    h\n}}\nblock b() -> m: float {{\n    uv.x\n}}\nout o = a + b"
    );
    let select = |_: &[isoline_lang::BlockInfo]| {
        ["a", "b"]
            .iter()
            .map(|b| ExtraOutput {
                name: b.to_string(),
                target: ExtraTarget::BlockOutput {
                    block: b.to_string(),
                    output: "m".into(),
                },
            })
            .collect()
    };
    let (c, extra) = compile_with_extra_outputs(&src, &opts(64), (16, 16), select);
    assert!(!c.has_errors());
    let extra = extra.unwrap();
    let names: Vec<&str> = extra
        .program
        .main
        .outputs
        .iter()
        .map(|o| o.name.as_str())
        .collect();
    assert_eq!(names, ["a", "b"]);
    assert_eq!(extra.gpu_program.main.outputs.len(), 2);
    // `a` reads `p`, so the thumbnail program computes it (#79).
    assert!(!extra.program.is_single() && !extra.gpu_program.is_single());
}

#[test]
fn the_pass_example_compiles_cleanly() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/blur.isoline");
    let src = std::fs::read_to_string(path).unwrap();
    let c = compiled(&src);
    assert!(c.diagnostics.is_empty(), "{:?}", c.diagnostics);
    let s = c.staged.unwrap();
    let res: Vec<Res> = s.passes.iter().map(|p| p.res).collect();
    assert_eq!(res, [Res::Fixed(256), Res::Auto, Res::Auto]);
    assert_eq!(s.validate(), Ok(()));
    assert_eq!(c.gpu_staged.unwrap().validate(), Ok(()));
    // Formatted, and formatting keeps the staged program.
    let once = isoline_lang::fmt::format(&src).unwrap();
    assert_eq!(once, src);
}

// ---------------------------------------------------------------- fmt

fn fmt(s: &str) -> String {
    isoline_lang::fmt::format(s).unwrap()
}

#[test]
fn fmt_keeps_with_on_the_line_in_source_order() {
    let src = "pass   p:float=fbm(uv)   with   addr = clamp ,res=  512\nlet q=p\n";
    let out = fmt(src);
    assert_eq!(
        out,
        "pass p: float = fbm(uv) with addr=clamp, res=512\nlet q = p\n"
    );
    assert_eq!(fmt(&out), out);
    // Settings keep their literal text, and `auto` is a word.
    assert_eq!(
        fmt("pass p = fbm(uv) with res = 2*256\n"),
        "pass p = fbm(uv) with res=2 * 256\n"
    );
    assert_eq!(
        fmt("pass p=uv.x with res=auto\n"),
        "pass p = uv.x with res=auto\n"
    );
}

#[test]
fn fmt_breaks_before_with_past_90_columns() {
    let src = "pass eroded = mix(fbm(uv, freq=4, octaves=6), ridged(uv, freq=6, octaves=6), 0.5) with res=512, addr=wrap\n";
    let out = fmt(src);
    assert_eq!(
        out,
        "pass eroded = mix(fbm(uv, freq=4, octaves=6), ridged(uv, freq=6, octaves=6), 0.5)\n    with res=512, addr=wrap\n"
    );
    assert_eq!(fmt(&out), out);
    // A broken chain keeps `with` after its last link when it fits.
    let src = "pass h = fbm(uv, freq=4, octaves=6) |> smoothstep(0.2, 0.8) |> invert |> remap(0.0, 1.0, 0.2, 0.9) with res=64\n";
    let out = fmt(src);
    assert_eq!(
        out,
        "pass h = fbm(uv, freq=4, octaves=6)\n    |> smoothstep(0.2, 0.8)\n    |> invert\n    |> remap(0.0, 1.0, 0.2, 0.9) with res=64\n"
    );
    assert_eq!(fmt(&out), out);
}

#[test]
fn fmt_runs_passes_with_lets_and_keeps_the_program() {
    let src = "#[preview]\npass mask=fbm(uv) with res=64\nlet soft=mask*2 // two\nout o=soft\n";
    let out = fmt(src);
    assert_eq!(
        out,
        "#[preview]\npass mask = fbm(uv) with res=64\nlet soft = mask * 2 // two\nout o = soft\n"
    );
    assert_eq!(fmt(&out), out);
    assert_eq!(staged(src).to_string(), staged(&out).to_string());
}

#[test]
fn fmt_keeps_a_pass_with_an_inner_comment_verbatim() {
    let src = "pass p = fbm(uv) with // grid\n    res=64\nout o = p\n";
    assert_eq!(fmt(src), src);
}
