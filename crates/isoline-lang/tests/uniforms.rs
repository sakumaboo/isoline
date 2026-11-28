//! Params as uniforms (#66, docs/design/compiler.md): which params are
//! structural, and the GPU's program (`Compiled::gpu_program`), where every
//! other param is a uniform slot. It must compute what the canonical program
//! computes, and keep its structure when a non-structural param changes.

use std::path::Path;

use isoline_core::{Op, Program, Staged, Texture};
use isoline_lang::{Compiled, Options, compile, render};

fn opts_with(params: Vec<(String, Vec<f64>)>) -> Options {
    Options {
        width: 64,
        height: 64,
        params,
        ..Options::default()
    }
}

fn clean_with(src: &str, params: Vec<(String, Vec<f64>)>) -> Compiled {
    let r = compile(src, &opts_with(params));
    let shown: Vec<String> = r
        .diagnostics
        .iter()
        .filter(|d| d.is_error())
        .map(|d| render(d, "t.isoline", src, false))
        .collect();
    assert!(shown.is_empty(), "{}", shown.join("\n"));
    r
}

fn clean(src: &str) -> Compiled {
    clean_with(src, Vec::new())
}

/// `(name, structural)` for every param of `src`.
fn flags(src: &str) -> Vec<(String, bool)> {
    clean(src)
        .params
        .into_iter()
        .map(|p| (p.name, p.structural))
        .collect()
}

fn structural(src: &str) -> Vec<String> {
    flags(src)
        .into_iter()
        .filter(|(_, s)| *s)
        .map(|(n, _)| n)
        .collect()
}

fn slots(p: &Program) -> usize {
    p.ops.iter().filter(|o| matches!(o, Op::Param(_))).count()
}

/// The two programs agree at a grid of coordinates. They differ only in
/// where constants come from, so the values are the same bit for bit.
fn assert_same_values(a: &Program, b: &Program, what: &str) {
    assert_same_values_with(a, b, &[], what);
}

/// [`assert_same_values`] for stages that read passes, from `passes`.
fn assert_same_values_with(a: &Program, b: &Program, passes: &[Option<&Texture>], what: &str) {
    let names =
        |p: &Program| -> Vec<_> { p.outputs.iter().map(|o| (o.name.clone(), o.ty)).collect() };
    assert_eq!(names(a), names(b), "{what}: outputs");
    for j in 0..7 {
        for i in 0..7 {
            let (u, v) = ((i as f32 + 0.3) / 7.0, (j as f32 + 0.6) / 7.0);
            let (x, y) = (a.eval_at_with(u, v, passes), b.eval_at_with(u, v, passes));
            for (ox, oy) in x.iter().zip(&y) {
                for (p, q) in ox.iter().zip(oy) {
                    assert!(
                        p.to_bits() == q.to_bits() || (p.is_nan() && q.is_nan()),
                        "{what}: at ({u}, {v}) {p} != {q}"
                    );
                }
            }
        }
    }
}

#[test]
fn floats_and_arithmetic_ints_are_uniforms() {
    let src = "param k = 0.5 in 0..1\nparam n: int = 3\nparam c: color = #336699\n\
               out o = uv.x * k + n * 0.1\nout col = c";
    assert!(structural(src).is_empty(), "{:?}", flags(src));
    let c = clean(src);
    let g = c.gpu_program.as_ref().unwrap();
    // `k` is a slot, the constant `n * 0.1` another, the colour four more.
    assert!(slots(g) >= 6, "{g}");
    assert_eq!(slots(c.program.as_ref().unwrap()), 0);
    assert_same_values(c.program.as_ref().unwrap(), g, "defaults");
}

#[test]
fn compile_time_arguments_make_params_structural() {
    // `octaves` and `seed` shape the IR.
    let src = "param o: int = 3\nparam s: int = 2\nparam f = 4.0\n\
               out n = fbm(uv, freq=f, octaves=o, seed=s)";
    // Tiling (the default) rounds a frequency to a period at compile time.
    assert_eq!(structural(src), ["o", "s", "f"], "{:?}", flags(src));
    // Without tiling a frequency is only a multiplier: a uniform.
    let untiled = format!("set tile = false\n{src}");
    assert_eq!(structural(&untiled), ["o", "s"], "{:?}", flags(&untiled));
    let c = clean(&untiled);
    assert_same_values(
        c.program.as_ref().unwrap(),
        c.gpu_program.as_ref().unwrap(),
        "untiled",
    );
    // Octave frequencies (`freq * lacunarity^i`) are slots of the scaled
    // value, rounded as the folded program rounds them.
    let lac = "set tile = false\nparam f = 3.7\n\
               out n = fbm(uv, freq=f, octaves=4, lacunarity=2.3)";
    assert!(structural(lac).is_empty(), "{:?}", flags(lac));
    let c = clean(lac);
    assert_same_values(
        c.program.as_ref().unwrap(),
        c.gpu_program.as_ref().unwrap(),
        "scaled frequencies",
    );
}

#[test]
fn a_param_through_a_fn_into_octaves_is_structural() {
    let src = "param o: int = 3\nparam a = 0.5\n\
               fn ridges(p: vec2, o: int, a: float) -> float = fbm(p, freq=4, octaves=o) * a\n\
               out r = ridges(uv, o, a)";
    assert_eq!(structural(src), ["o"], "{:?}", flags(src));
    // Per call site: the same fn called with a literal leaves `o` alone.
    let lit = "param o: int = 3\n\
               fn ridges(p: vec2, o: int) -> float = fbm(p, freq=4, octaves=o)\n\
               out r = ridges(uv, 3) + o * 0.1";
    assert!(structural(lit).is_empty(), "{:?}", flags(lit));
}

#[test]
fn params_feeding_structural_ones_and_settings_are_structural() {
    // `base` only reaches `octaves` through `o`; `s` sets the seed.
    let src = "param base: int = 2\nparam o: int = base + 1\nparam s: int = 5\n\
               param k = 0.25\nset seed = s\n\
               out n = fbm(uv, freq=4, octaves=o) * k";
    assert_eq!(structural(src), ["base", "o", "s"], "{:?}", flags(src));
}

#[test]
fn soft_edges_stay_exact_when_soft_is_a_uniform() {
    // `fill` takes a hard edge for `soft = 0`; with `soft` a uniform it picks
    // per bake, so 0 still means a hard edge.
    let src = "param soft = 0.0 in 0..0.1\nout m = (uv.x - 0.5) |> as_sdf() |> fill(soft=soft)";
    assert!(structural(src).is_empty(), "{:?}", flags(src));
    for v in [0.0, 0.05] {
        let c = clean_with(src, vec![("soft".into(), vec![v])]);
        let (p, g) = (c.program.unwrap(), c.gpu_program.unwrap());
        assert_same_values(&p, &g, &format!("soft = {v}"));
    }
}

#[test]
fn a_non_structural_change_keeps_the_structure() {
    let src = std::fs::read_to_string(examples().join("bricks_blocks.isoline")).unwrap();
    let a = clean_with(&src, vec![("gap".into(), vec![0.03])]);
    let b = clean_with(&src, vec![("gap".into(), vec![0.07])]);
    let (ga, gb) = (a.gpu_program.unwrap(), b.gpu_program.unwrap());
    assert!(ga.same_structure(&gb));
    assert_ne!(ga.uniforms, gb.uniforms);
    // The canonical programs differ: the CPU folds the new value.
    assert_ne!(a.program, b.program);
    // A structural change gives a new structure.
    let s = "param o: int = 3\nout n = fbm(uv, freq=4, octaves=o)";
    let x = clean_with(s, vec![("o".into(), vec![3.0])])
        .gpu_program
        .unwrap();
    let y = clean_with(s, vec![("o".into(), vec![5.0])])
        .gpu_program
        .unwrap();
    assert!(!x.same_structure(&y));
}

// ---- literals (#138) -----------------------------------------------------------

/// The text of each structural literal of `src`, in source order.
fn structural_literals(src: &str) -> Vec<&str> {
    clean(src)
        .structural_literals
        .iter()
        .map(|s| &src[s.start as usize..s.end as usize])
        .collect()
}

/// `src` with the first `from` replaced by `to`.
fn edit(src: &str, from: &str, to: &str) -> String {
    assert!(src.contains(from), "{from}");
    src.replacen(from, to, 1)
}

#[test]
fn literals_a_builtin_needs_are_structural_and_the_rest_uniforms() {
    // Octaves, seed and a tiled frequency shape the IR; edges, the colour
    // and the multiplier do not. Lacunarity and gain are folded into the
    // octaves' constants, so they shape it too.
    let src = "out n = smoothstep(0.31, 0.62, fbm(uv, freq=4, octaves=3, seed=7, gain=0.45)) * 1.5\n\
               out c = gradient_map(uv.x, [0.0: #102030, 1.0: #a0b0c0])\n\
               out b = blur(uv.x, 0.02)";
    assert_eq!(structural_literals(src), ["4", "3", "7", "0.45"]);
    let c = clean(src);
    let g = c.gpu_program.as_ref().unwrap();
    // 0.31, 0.62, 1.5, two stop positions, six colour channels (an opaque
    // alpha stays 1); the blur radius is a uniform of its kernel.
    assert!(slots(g) >= 11, "{g}");
    assert_eq!(slots(c.program.as_ref().unwrap()), 0);
    let (cpu, gpu) = (c.staged.as_ref().unwrap(), c.gpu_staged.as_ref().unwrap());
    assert_same_stages(cpu, gpu, "defaults");
    // Untiled, the frequency is a multiplier: a uniform.
    let untiled = format!("set tile = false\n{src}");
    assert_eq!(structural_literals(&untiled), ["3", "7", "0.45"]);
    // A literal through a let, a block input and a fn argument into
    // `octaves` is structural there; the same literal elsewhere is not.
    let through = "let o = 3\nblock b(k: int = 2) -> v: float { fbm(uv, octaves=k) }\n\
                   fn f(p: vec2, n: int) -> float = fbm(p, octaves=n)\n\
                   out a = fbm(uv, octaves=o) + b.v + f(uv, 4) + 0.25";
    assert_eq!(structural_literals(through), ["3", "2", "4"]);
}

#[test]
fn a_literal_edit_keeps_the_structure_and_a_structural_one_does_not() {
    let src = std::fs::read_to_string(examples().join("bricks_blocks.isoline")).unwrap();
    let base = clean(&src).gpu_staged.unwrap();
    let same = |a: &Staged, b: &Staged| {
        a.main.same_structure(&b.main)
            && a.passes.len() == b.passes.len()
            && a.passes
                .iter()
                .zip(&b.passes)
                .all(|(p, q)| match (&p.kind, &q.kind) {
                    (isoline_core::PassKind::Eval(x), isoline_core::PassKind::Eval(y)) => {
                        x.same_structure(y)
                    }
                    (x, y) => x == y,
                })
    };
    let lits = clean(&src).structural_literals;
    let mut moved = 0;
    // Every float literal outside attributes that is not structural.
    for t in isoline_lang::lexer::lex(&src).tokens {
        let text = &src[t.span.start as usize..t.span.end as usize];
        let line = src[..t.span.start as usize].rsplit('\n').next().unwrap();
        if t.tok != isoline_lang::lexer::Tok::Float
            || lits.contains(&t.span)
            || line.trim_start().starts_with("#[")
            || line.contains(" in ")
        {
            continue;
        }
        let v: f64 = text.parse().unwrap();
        let mut s = src.clone();
        s.replace_range(
            t.span.start as usize..t.span.end as usize,
            &format!("{:?}", v * 1.07 + 0.01),
        );
        let c = clean(&s);
        let g = c.gpu_staged.unwrap();
        assert!(same(&base, &g), "`{text}` at {}", t.span.start);
        assert_ne!(g.main.uniforms, base.main.uniforms, "`{text}`");
        assert_same_stages(c.staged.as_ref().unwrap(), &g, text);
        moved += 1;
    }
    assert!(moved >= 5, "{moved}");
    // A structural literal gives a new structure.
    let s = "out n = fbm(uv, freq=4, octaves=3)";
    let x = clean(s).gpu_staged.unwrap();
    let y = clean(&edit(s, "octaves=3", "octaves=4"))
        .gpu_staged
        .unwrap();
    assert!(!same(&x, &y));
}

#[test]
fn past_the_cap_literals_are_compiled_in() {
    // More literals than uniform slots: the rest are constants, and the
    // values are still the canonical ones.
    let n = isoline_lang::lower::MAX_UNIFORMS + 40;
    // A balanced sum, so the tree stays shallow.
    fn sum(lo: usize, hi: usize) -> String {
        if hi - lo == 1 {
            return format!("uv.y * {}.5", lo % 97);
        }
        let mid = (lo + hi) / 2;
        format!("({} + {})", sum(lo, mid), sum(mid, hi))
    }
    let src = format!("out o = {}", sum(0, n));
    let c = clean(&src);
    let g = c.gpu_program.as_ref().unwrap();
    assert_eq!(g.uniforms.len(), isoline_lang::lower::MAX_UNIFORMS);
    assert_eq!(
        isoline_gpu_params_size(g.uniforms.len()),
        16384,
        "the uniform block fills 16 KiB"
    );
    assert_same_values(c.program.as_ref().unwrap(), g, "capped");
}

/// The uniform block's size for `n` slots (`isoline_gpu::wgsl::params_size`:
/// a 32-byte head, then the slots four to a 16-byte `vec4`).
fn isoline_gpu_params_size(n: usize) -> usize {
    32 + 16 * n.div_ceil(4)
}

fn examples() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples"))
}

/// A small deterministic generator (no dependency).
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Random values for the non-structural params of `c`, within their ranges.
fn random_params(c: &Compiled, rng: &mut Lcg) -> Vec<(String, Vec<f64>)> {
    c.params
        .iter()
        .filter(|p| !p.structural)
        .map(|p| {
            let (lo, hi) = p.range.unwrap_or((0.0, 1.0));
            let v = p
                .value
                .iter()
                .map(|_| {
                    let x = lo + (hi - lo) * rng.next();
                    if p.ty == isoline_core::Type::Int {
                        x.round()
                    } else {
                        x
                    }
                })
                .collect();
            (p.name.clone(), v)
        })
        .collect()
}

/// Every stage of `a` computes what the same stage of `b` does, each pass
/// read from the same stand-in texture (a 5×5 grid of distinct values), as
/// the stages differ only in where constants come from.
fn assert_same_stages(a: &Staged, b: &Staged, what: &str) {
    assert_eq!(a.passes.len(), b.passes.len(), "{what}: passes");
    let textures: Vec<Texture> = a
        .passes
        .iter()
        .map(|p| {
            let n = p.channels as usize * 25;
            let data = (0..n).map(|i| (i as f32 * 0.37).sin()).collect();
            Texture::new(5, 5, p.channels as usize, p.addr, data)
        })
        .collect();
    let passes: Vec<Option<&Texture>> = textures.iter().map(Some).collect();
    for (k, (pa, pb)) in a.passes.iter().zip(&b.passes).enumerate() {
        if let (Some(x), Some(y)) = (pa.program(), pb.program()) {
            assert_same_values_with(x, y, &passes, &format!("{what}, pass {k}"));
        }
    }
    assert_same_values_with(&a.main, &b.main, &passes, what);
}

#[test]
fn every_example_computes_the_same_values_with_random_params() {
    let mut rng = Lcg(66);
    let mut seen = 0;
    for entry in std::fs::read_dir(examples()).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "isoline") {
            continue;
        }
        let src = std::fs::read_to_string(&path).unwrap();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let c = clean(&src);
        let g = c.gpu_staged.as_ref().unwrap();
        assert_same_stages(c.staged.as_ref().unwrap(), g, &name);
        for _ in 0..3 {
            let params = random_params(&c, &mut rng);
            let r = clean_with(&src, params.clone());
            let rg = r.gpu_staged.as_ref().unwrap();
            assert!(
                g.passes.len() == rg.passes.len()
                    && g.main.same_structure(&rg.main)
                    && g.passes.iter().zip(&rg.passes).all(|(a, b)| {
                        a.res == b.res
                            && match (a.program(), b.program()) {
                                (Some(a), Some(b)) => a.same_structure(b),
                                (a, b) => a.is_none() && b.is_none(),
                            }
                    }),
                "{name}: {params:?} changed the structure"
            );
            assert_same_stages(
                r.staged.as_ref().unwrap(),
                rg,
                &format!("{name} {params:?}"),
            );
        }
        seen += 1;
    }
    assert!(seen >= 7);
}
