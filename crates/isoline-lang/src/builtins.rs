//! The builtin catalogue. Each entry declares its signature (driving type
//! checking, argument binding, error messages, `isoline nodes` and editor
//! completion) and a lowering function that emits IR. Only the noise kernels
//! are intrinsics; everything else is expressed in IR.

use std::sync::LazyLock;

use isoline_core::{BinOp, Intrinsic, Reg, TernOp, Type, UnOp};

use crate::check::{TArg, TCall, kind_name};
use crate::lower::{Lowerer, V};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Category {
    Domain,
    Noise,
    Pattern,
    SdfPrimitive,
    SdfOperator,
    SdfMask,
    Adjust,
    Derived,
    Output,
    Math,
}

impl Category {
    pub fn name(self) -> &'static str {
        match self {
            Category::Domain => "domain",
            Category::Noise => "noise",
            Category::Pattern => "pattern",
            Category::SdfPrimitive => "sdf primitive",
            Category::SdfOperator => "sdf operator",
            Category::SdfMask => "sdf → mask",
            Category::Adjust => "adjust",
            Category::Derived => "derived",
            Category::Output => "output",
            Category::Math => "math",
        }
    }

    pub const ALL: [Category; 10] = [
        Category::Domain,
        Category::Noise,
        Category::Pattern,
        Category::SdfPrimitive,
        Category::SdfOperator,
        Category::SdfMask,
        Category::Adjust,
        Category::Derived,
        Category::Output,
        Category::Math,
    ];
}

/// Parameter kinds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Float,
    Vec2,
    Vec3,
    Vec4,
    Color,
    /// Numeric `T`; all generic params of a call unify, scalars broadcast.
    Generic,
    /// Strictly an `sdf`.
    Sdf,
    /// Compile-time integer.
    ConstInt,
    /// Compile-time float.
    ConstFloat,
    /// Noise frequency: compile-time when tiling (rounded to an integer period).
    Freq,
    /// Generic field passed unevaluated (sampled at other coordinates).
    Field,
    /// Scalar field passed unevaluated.
    FloatField,
    /// SDF field passed unevaluated.
    SdfField,
    Enum(&'static [&'static str]),
    Stops,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Dflt {
    Required,
    Num(f64),
    Uv,
    Enum(&'static str),
}

#[derive(Clone, Debug)]
pub struct Param {
    pub name: &'static str,
    pub kind: Kind,
    pub default: Dflt,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ret {
    Fixed(Type),
    /// `T` (an `sdf` stays an `sdf`).
    Generic,
    /// `T`, but `sdf` becomes `float` (the result is no longer a distance).
    Value,
    /// The type of the gradient stop values.
    Stops,
}

pub type LowerFn = fn(&mut Lowerer, &TCall) -> V;

pub struct Builtin {
    pub name: &'static str,
    pub category: Category,
    pub doc: &'static str,
    pub params: Vec<Param>,
    pub ret: Ret,
    pub lower: LowerFn,
}

impl std::fmt::Debug for Builtin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name)
    }
}

impl Builtin {
    /// Human-readable signature, e.g. `fbm(p: vec2 = uv, freq: float = 4, ...) -> float`.
    pub fn signature(&self) -> String {
        let ps: Vec<String> = self
            .params
            .iter()
            .map(|p| {
                let ty = match p.kind {
                    Kind::Enum(opts) => opts.join("|"),
                    Kind::Field | Kind::FloatField | Kind::SdfField => {
                        format!("field {}", kind_name(p.kind))
                    }
                    k => kind_name(k).to_string(),
                };
                match p.default {
                    Dflt::Required => format!("{}: {ty}", p.name),
                    Dflt::Num(v) => format!("{}: {ty} = {v}", p.name),
                    Dflt::Uv => format!("{}: {ty} = uv", p.name),
                    Dflt::Enum(s) => format!("{}: {ty} = {s}", p.name),
                }
            })
            .collect();
        let ret = match self.ret {
            Ret::Fixed(t) => t.name(),
            Ret::Generic | Ret::Value => "T",
            Ret::Stops => "T (of stops)",
        };
        format!("{}({}) -> {ret}", self.name, ps.join(", "))
    }
}

fn p(name: &'static str, kind: Kind, default: Dflt) -> Param {
    Param {
        name,
        kind,
        default,
    }
}

use Dflt::{Num, Required as Req, Uv};

fn req(name: &'static str, kind: Kind) -> Param {
    p(name, kind, Req)
}

fn num(name: &'static str, kind: Kind, v: f64) -> Param {
    p(name, kind, Num(v))
}

fn puv() -> Param {
    p("p", Kind::Vec2, Uv)
}

const BASIS: &[&str] = &["perlin", "value", "simplex", "worley"];
const BLEND_MODES: &[&str] = &[
    "normal",
    "multiply",
    "screen",
    "overlay",
    "add",
    "subtract",
    "darken",
    "lighten",
    "difference",
];

pub static CATALOGUE: LazyLock<Vec<Builtin>> = LazyLock::new(catalogue);

/// All builtins named `name` (overloads are contiguous, most specific first).
pub fn lookup(name: &str) -> Vec<&'static Builtin> {
    CATALOGUE.iter().filter(|b| b.name == name).collect()
}

/// All distinct builtin names.
pub fn names() -> Vec<&'static str> {
    let mut v: Vec<&str> = CATALOGUE.iter().map(|b| b.name).collect();
    v.dedup();
    v
}

fn b(
    name: &'static str,
    category: Category,
    doc: &'static str,
    params: Vec<Param>,
    ret: Ret,
    lower: LowerFn,
) -> Builtin {
    Builtin {
        name,
        category,
        doc,
        params,
        ret,
        lower,
    }
}

// ---------------------------------------------------------------- helpers

#[derive(Clone, Copy)]
enum Freq {
    Const(f64),
    Dyn(Reg),
}

#[derive(Clone, Copy, PartialEq)]
enum Basis {
    Value,
    Perlin,
    Simplex,
    Worley,
}

fn basis_of(s: &str) -> Basis {
    match s {
        "value" => Basis::Value,
        "simplex" => Basis::Simplex,
        "worley" => Basis::Worley,
        _ => Basis::Perlin,
    }
}

/// Frequency of argument `i` multiplied by `scale`; in tile mode rounded to an
/// integer period (even for simplex), warning when the written value changed.
fn freq(lw: &mut Lowerer, call: &TCall, i: usize, scale: f64, even: bool) -> Freq {
    match lw.konst(call, i) {
        Some(f) => {
            let f = f * scale;
            if !lw.tile {
                return Freq::Const(f);
            }
            let p = if even {
                ((f / 2.0).round() * 2.0).max(2.0)
            } else {
                f.round().max(1.0)
            };
            if p != f && scale == 1.0 {
                let span = match &call.args[i] {
                    TArg::Expr(e) => e.span,
                    _ => call.span,
                };
                let what = if even {
                    "an even integer"
                } else {
                    "an integer"
                };
                lw.warn(
                    "W0001",
                    span,
                    format!("frequency {f} rounded to {p} so the noise tiles"),
                    format!("tiling needs {what} here"),
                );
            }
            Freq::Const(p)
        }
        None => Freq::Dyn(lw.argf(call, i)),
    }
}

/// Evaluate a lattice noise at `p` with the given frequency.
fn noise(lw: &mut Lowerer, basis: Basis, p: V, f: Freq, seed: Reg, jitter: Reg) -> Reg {
    let (x, y, per) = lattice(lw, p, f);
    match basis {
        Basis::Value => lw.b.intr(Intrinsic::Value, &[x, y, per, per, seed]),
        Basis::Perlin => lw.b.intr(Intrinsic::Perlin, &[x, y, per, per, seed]),
        Basis::Simplex => lw.b.intr(Intrinsic::Simplex, &[x, y, per, per, seed]),
        Basis::Worley => {
            lw.b.intr(Intrinsic::WorleyF1, &[x, y, per, per, seed, jitter])
        }
    }
}

fn lattice(lw: &mut Lowerer, p: V, f: Freq) -> (Reg, Reg, Reg) {
    match f {
        Freq::Const(k) => {
            let kr = lw.c(k as f32);
            let x = lw.mul(p.x(), kr);
            let y = lw.mul(p.y(), kr);
            let per = if lw.tile { kr } else { lw.c(0.0) };
            (x, y, per)
        }
        Freq::Dyn(r) => {
            let x = lw.mul(p.x(), r);
            let y = lw.mul(p.y(), r);
            (x, y, lw.c(0.0))
        }
    }
}

fn seed_arg(lw: &mut Lowerer, call: &TCall, i: usize, extra: i64) -> Reg {
    let node = lw.konst(call, i).unwrap_or(0.0) as i64;
    lw.seed(node + extra)
}

fn simple_noise(lw: &mut Lowerer, call: &TCall, basis: Basis) -> V {
    let pv = lw.arg(call, 0);
    let f = freq(lw, call, 1, 1.0, basis == Basis::Simplex);
    let s = seed_arg(lw, call, 2, 0);
    let j = lw.c(1.0);
    V::scalar(noise(lw, basis, pv, f, s, j))
}

fn worley_pair(lw: &mut Lowerer, call: &TCall) -> (Reg, Reg) {
    let pv = lw.arg(call, 0);
    let f = freq(lw, call, 1, 1.0, false);
    let jitter = lw.argf(call, 2);
    let s = seed_arg(lw, call, 3, 0);
    let (x, y, per) = lattice(lw, pv, f);
    let f1 = lw.b.intr(Intrinsic::WorleyF1, &[x, y, per, per, s, jitter]);
    let f2 = lw.b.intr(Intrinsic::WorleyF2, &[x, y, per, per, s, jitter]);
    (f1, f2)
}

#[derive(Clone, Copy, PartialEq)]
enum Fractal {
    Fbm,
    Ridged,
    Billow,
}

fn fractal(lw: &mut Lowerer, call: &TCall, mode: Fractal) -> V {
    let pv = lw.arg(call, 0);
    let octaves = lw.konst(call, 2).unwrap_or(1.0).clamp(1.0, 16.0) as i64;
    let lac = lw.konst(call, 3).unwrap_or(2.0);
    let gain = lw.konst(call, 4).unwrap_or(0.5);
    let basis = basis_of(lw.enum_arg(call, 5));
    let one = lw.c(1.0);
    let mut sum: Option<Reg> = None;
    let mut amp = 1.0f64;
    let mut norm = 0.0f64;
    for i in 0..octaves {
        let f = match freq(lw, call, 1, lac.powi(i as i32), basis == Basis::Simplex) {
            Freq::Dyn(r) => {
                let k = lw.c(lac.powi(i as i32) as f32);
                Freq::Dyn(lw.mul(r, k))
            }
            c => c,
        };
        let s = seed_arg(lw, call, 6, i * 1013);
        let n = noise(lw, basis, pv, f, s, one);
        let n = match mode {
            Fractal::Fbm => n,
            Fractal::Ridged => {
                let s = signed(lw, n);
                let a = lw.abs(s);
                let r = lw.rsubc(1.0, a);
                lw.mul(r, r)
            }
            Fractal::Billow => {
                let s = signed(lw, n);
                lw.abs(s)
            }
        };
        let term = lw.mulc(n, amp as f32);
        sum = Some(match sum {
            None => term,
            Some(acc) => lw.add(acc, term),
        });
        norm += amp;
        amp *= gain;
    }
    let total = sum.unwrap();
    V::scalar(lw.mulc(total, (1.0 / norm) as f32))
}

/// `2n - 1`
fn signed(lw: &mut Lowerer, n: Reg) -> Reg {
    let t = lw.mulc(n, 2.0);
    lw.addc(t, -1.0)
}

fn box_sdf(lw: &mut Lowerer, px: Reg, py: Reg, hx: Reg, hy: Reg) -> Reg {
    let ax = lw.abs(px);
    let ay = lw.abs(py);
    let qx = lw.sub(ax, hx);
    let qy = lw.sub(ay, hy);
    let z = lw.c(0.0);
    let mx = lw.max(qx, z);
    let my = lw.max(qy, z);
    let outside = lw.length2(mx, my);
    let m = lw.max(qx, qy);
    let inside = lw.min(m, z);
    lw.add(outside, inside)
}

/// Sample a scalar field at `uv + (du, dv)`.
fn sample_offset(lw: &mut Lowerer, f: &crate::check::TExpr, du: f32, dv: f32) -> Reg {
    let (u, v) = lw.coord();
    let du = lw.c(du);
    let dv = lw.c(dv);
    let u2 = lw.add(u, du);
    let v2 = lw.add(v, dv);
    lw.expr_at(f, u2, v2).x()
}

fn smooth_k(lw: &mut Lowerer, a: Reg, b: Reg, k: Reg, mode: u8) -> Reg {
    // Polynomial smooth min/max (Inigo Quilez). mode: 0 union, 1 intersect, 2 subtract (a - b).
    let half = lw.c(0.5);
    match mode {
        0 => {
            let d = lw.sub(b, a);
            let q = lw.div(d, k);
            let q = lw.mul(q, half);
            let h = lw.add(half, q);
            let h = lw.clamp01(h);
            let m = lw.mix(b, a, h);
            let omh = lw.rsubc(1.0, h);
            let kh = lw.mul(k, h);
            let c = lw.mul(kh, omh);
            lw.sub(m, c)
        }
        1 => {
            let d = lw.sub(b, a);
            let q = lw.div(d, k);
            let q = lw.mul(q, half);
            let h = lw.sub(half, q);
            let h = lw.clamp01(h);
            let m = lw.mix(b, a, h);
            let omh = lw.rsubc(1.0, h);
            let kh = lw.mul(k, h);
            let c = lw.mul(kh, omh);
            lw.add(m, c)
        }
        _ => {
            let s = lw.add(a, b);
            let q = lw.div(s, k);
            let q = lw.mul(q, half);
            let h = lw.sub(half, q);
            let h = lw.clamp01(h);
            let nb = lw.neg(b);
            let m = lw.mix(a, nb, h);
            let omh = lw.rsubc(1.0, h);
            let kh = lw.mul(k, h);
            let c = lw.mul(kh, omh);
            lw.add(m, c)
        }
    }
}

fn fill(lw: &mut Lowerer, s: Reg, soft: Reg, soft_k: Option<f64>) -> Reg {
    if soft_k == Some(0.0) {
        let z = lw.c(0.0);
        let st = lw.bin(BinOp::Step, z, s);
        lw.rsubc(1.0, st)
    } else {
        let ns = lw.neg(soft);
        let sm = lw.tern(TernOp::Smoothstep, ns, soft, s);
        lw.rsubc(1.0, sm)
    }
}

fn un_generic(op: UnOp) -> LowerFn {
    // Non-capturing closures per op (fn pointers cannot capture `op`).
    match op {
        UnOp::Abs => |lw, c| {
            let a = lw.arg(c, 0);
            lw.vmap(a, |lw, r| lw.un(UnOp::Abs, r))
        },
        UnOp::Floor => |lw, c| {
            let a = lw.arg(c, 0);
            lw.vmap(a, |lw, r| lw.un(UnOp::Floor, r))
        },
        UnOp::Ceil => |lw, c| {
            let a = lw.arg(c, 0);
            lw.vmap(a, |lw, r| lw.un(UnOp::Ceil, r))
        },
        UnOp::Fract => |lw, c| {
            let a = lw.arg(c, 0);
            lw.vmap(a, |lw, r| lw.un(UnOp::Fract, r))
        },
        UnOp::Sqrt => |lw, c| {
            let a = lw.arg(c, 0);
            lw.vmap(a, |lw, r| lw.un(UnOp::Sqrt, r))
        },
        UnOp::Sin => |lw, c| {
            let a = lw.arg(c, 0);
            lw.vmap(a, |lw, r| lw.un(UnOp::Sin, r))
        },
        UnOp::Cos => |lw, c| {
            let a = lw.arg(c, 0);
            lw.vmap(a, |lw, r| lw.un(UnOp::Cos, r))
        },
        UnOp::Tan => |lw, c| {
            let a = lw.arg(c, 0);
            lw.vmap(a, |lw, r| lw.un(UnOp::Tan, r))
        },
        UnOp::Exp => |lw, c| {
            let a = lw.arg(c, 0);
            lw.vmap(a, |lw, r| lw.un(UnOp::Exp, r))
        },
        UnOp::Log => |lw, c| {
            let a = lw.arg(c, 0);
            lw.vmap(a, |lw, r| lw.un(UnOp::Log, r))
        },
        UnOp::Sign => |lw, c| {
            let a = lw.arg(c, 0);
            lw.vmap(a, |lw, r| lw.un(UnOp::Sign, r))
        },
        UnOp::Round => |lw, c| {
            let a = lw.arg(c, 0);
            lw.vmap(a, |lw, r| lw.un(UnOp::Round, r))
        },
        UnOp::Trunc | UnOp::Neg => unreachable!(),
    }
}

// ---------------------------------------------------------------- catalogue

fn catalogue() -> Vec<Builtin> {
    use Category::*;
    use Kind as K;
    let float = Ret::Fixed(Type::Float);
    let sdf = Ret::Fixed(Type::Sdf);
    let vec2 = Ret::Fixed(Type::Vec2);
    let mut v = vec![
        // ---------------------------------------------------------- domain
        b(
            "at",
            Domain,
            "Evaluate the field `f` with `uv := q` (domain warping, re-sampling). Method form: `f.at(q)`.",
            vec![req("f", K::Field), req("q", K::Vec2)],
            Ret::Generic,
            |lw, c| {
                let q = lw.arg(c, 1);
                let f = lw.arg_expr(c, 0);
                lw.expr_at(f, q.x(), q.y())
            },
        ),
        b(
            "warp",
            Domain,
            "Domain warp: evaluate `f` at `uv + by`.",
            vec![req("f", K::Field), req("by", K::Vec2)],
            Ret::Generic,
            |lw, c| {
                let by = lw.arg(c, 1);
                let (u, v) = lw.coord();
                let u2 = lw.add(u, by.x());
                let v2 = lw.add(v, by.y());
                let f = lw.arg_expr(c, 0);
                lw.expr_at(f, u2, v2)
            },
        ),
        b(
            "repeat",
            Domain,
            "Domain repetition: local coordinates centred in each of `n` cells per axis, in uv units. Tiles for integer `n`.",
            vec![req("p", K::Vec2), req("n", K::Vec2)],
            vec2,
            |lw, c| {
                let p = lw.arg(c, 0);
                let n = lw.arg(c, 1);
                lw.vzip(p, n, |lw, x, k| {
                    let s = lw.mul(x, k);
                    let f = lw.fract(s);
                    let f = lw.addc(f, -0.5);
                    lw.div(f, k)
                })
            },
        ),
        b(
            "cell_id",
            Domain,
            "Integer cell coordinates of `p` on an `n`-per-axis grid (wrapped into 0..n when tiling).",
            vec![req("p", K::Vec2), req("n", K::Vec2)],
            vec2,
            |lw, c| {
                let p = lw.arg(c, 0);
                let n = lw.arg(c, 1);
                let tile = lw.tile;
                lw.vzip(p, n, |lw, x, k| {
                    let s = lw.mul(x, k);
                    let f = lw.floor(s);
                    if tile { lw.bin(BinOp::Mod, f, k) } else { f }
                })
            },
        ),
        b(
            "rotate",
            Domain,
            "Rotate the vector `p` by `angle` radians around the origin.",
            vec![req("p", K::Vec2), req("angle", K::Float)],
            vec2,
            |lw, c| {
                let p = lw.arg(c, 0);
                let a = lw.argf(c, 1);
                let co = lw.un(UnOp::Cos, a);
                let si = lw.un(UnOp::Sin, a);
                let xc = lw.mul(p.x(), co);
                let ys = lw.mul(p.y(), si);
                let xs = lw.mul(p.x(), si);
                let yc = lw.mul(p.y(), co);
                let x = lw.sub(xc, ys);
                let y = lw.add(xs, yc);
                V::from_slice(&[x, y])
            },
        ),
        // ---------------------------------------------------------- noise
        b(
            "value",
            Noise,
            "Value noise in [0, 1).",
            vec![
                puv(),
                num("freq", K::Freq, 8.0),
                num("seed", K::ConstInt, 0.0),
            ],
            float,
            |lw, c| simple_noise(lw, c, Basis::Value),
        ),
        b(
            "perlin",
            Noise,
            "Gradient (Perlin) noise in [0, 1].",
            vec![
                puv(),
                num("freq", K::Freq, 8.0),
                num("seed", K::ConstInt, 0.0),
            ],
            float,
            |lw, c| simple_noise(lw, c, Basis::Perlin),
        ),
        b(
            "simplex",
            Noise,
            "Simplex noise on a triangular lattice, approx. [0, 1]. Tiling rounds `freq` to an even integer.",
            vec![
                puv(),
                num("freq", K::Freq, 8.0),
                num("seed", K::ConstInt, 0.0),
            ],
            float,
            |lw, c| simple_noise(lw, c, Basis::Simplex),
        ),
        b(
            "worley",
            Noise,
            "Cellular noise: distance to the nearest feature point (F1), in cell units.",
            vec![
                puv(),
                num("freq", K::Freq, 8.0),
                num("jitter", K::Float, 1.0),
                num("seed", K::ConstInt, 0.0),
            ],
            float,
            |lw, c| V::scalar(worley_pair(lw, c).0),
        ),
        b(
            "worley_f2",
            Noise,
            "Cellular noise: distance to the second-nearest feature point (F2).",
            vec![
                puv(),
                num("freq", K::Freq, 8.0),
                num("jitter", K::Float, 1.0),
                num("seed", K::ConstInt, 0.0),
            ],
            float,
            |lw, c| V::scalar(worley_pair(lw, c).1),
        ),
        b(
            "worley_edge",
            Noise,
            "Cellular edges: F2 - F1 (0 on cell borders).",
            vec![
                puv(),
                num("freq", K::Freq, 8.0),
                num("jitter", K::Float, 1.0),
                num("seed", K::ConstInt, 0.0),
            ],
            float,
            |lw, c| {
                let (f1, f2) = worley_pair(lw, c);
                V::scalar(lw.sub(f2, f1))
            },
        ),
        b(
            "rand",
            Noise,
            "Random value in [0, 1) per integer cell of `p`, e.g. `rand(cell_id(uv, 8))`; `rand(uv / texel)` is per-pixel white noise.",
            vec![puv(), num("seed", K::ConstInt, 0.0)],
            float,
            |lw, c| {
                let p = lw.arg(c, 0);
                let s = seed_arg(lw, c, 1, 0);
                V::scalar(lw.b.intr(Intrinsic::Hash, &[p.x(), p.y(), s]))
            },
        ),
        b(
            "curl",
            Noise,
            "Divergence-free 2D flow field: the curl of a Perlin potential (lattice units). Good for `warp`.",
            vec![
                puv(),
                num("freq", K::Freq, 4.0),
                num("seed", K::ConstInt, 0.0),
            ],
            vec2,
            |lw, c| {
                let p = lw.arg(c, 0);
                let f = freq(lw, c, 1, 1.0, false);
                let s = seed_arg(lw, c, 2, 0);
                let one = lw.c(1.0);
                const D: f32 = 0.01; // step in lattice units
                let e = match f {
                    Freq::Const(k) => lw.c(D / k as f32),
                    Freq::Dyn(r) => {
                        let d = lw.c(D);
                        lw.div(d, r)
                    }
                };
                let z = lw.c(0.0);
                let sample = |lw: &mut Lowerer, dx: Reg, dy: Reg| {
                    let x = lw.add(p.x(), dx);
                    let y = lw.add(p.y(), dy);
                    noise(lw, Basis::Perlin, V::from_slice(&[x, y]), f, s, one)
                };
                let ne = lw.neg(e);
                let xp = sample(lw, e, z);
                let xm = sample(lw, ne, z);
                let yp = sample(lw, z, e);
                let ym = sample(lw, z, ne);
                let dx = lw.sub(xp, xm);
                let dy = lw.sub(yp, ym);
                let k = 1.0 / (2.0 * D);
                let cx = lw.mulc(dy, k);
                let cy = lw.mulc(dx, -k);
                V::from_slice(&[cx, cy])
            },
        ),
    ];
    let fractal_params = || {
        vec![
            puv(),
            num("freq", K::Freq, 4.0),
            num("octaves", K::ConstInt, 5.0),
            num("lacunarity", K::ConstFloat, 2.0),
            num("gain", K::ConstFloat, 0.5),
            p("basis", K::Enum(BASIS), Dflt::Enum("perlin")),
            num("seed", K::ConstInt, 0.0),
        ]
    };
    v.extend([
        b(
            "fbm",
            Noise,
            "Fractal Brownian motion: normalised sum of `octaves` layers of `basis` noise, in [0, 1].",
            fractal_params(),
            float,
            |lw, c| fractal(lw, c, Fractal::Fbm),
        ),
        b(
            "ridged",
            Noise,
            "Ridged multifractal: sum of (1 - |2n - 1|)², in [0, 1].",
            fractal_params(),
            float,
            |lw, c| fractal(lw, c, Fractal::Ridged),
        ),
        b(
            "billow",
            Noise,
            "Billow noise: sum of |2n - 1|, in [0, 1].",
            fractal_params(),
            float,
            |lw, c| fractal(lw, c, Fractal::Billow),
        ),
        // ---------------------------------------------------------- patterns
        b(
            "checker",
            Pattern,
            "Checkerboard of `n` cells per axis: 0 or 1.",
            vec![puv(), num("n", K::Vec2, 8.0)],
            float,
            |lw, c| {
                let p = lw.arg(c, 0);
                let n = lw.arg(c, 1);
                let xs = lw.mul(p.x(), n.x());
                let ys = lw.mul(p.y(), n.y());
                let fx = lw.floor(xs);
                let fy = lw.floor(ys);
                let s = lw.add(fx, fy);
                let two = lw.c(2.0);
                V::scalar(lw.bin(BinOp::Mod, s, two))
            },
        ),
        b(
            "bricks",
            Pattern,
            "Running-bond bricks: per-brick box SDF (negative inside). Rows are shifted by `offset` bricks; tiles when `rows * offset` is an integer.",
            vec![
                puv(),
                num("rows", K::Float, 8.0),
                num("cols", K::Float, 4.0),
                num("offset", K::Float, 0.5),
                num("gap", K::Float, 0.0),
            ],
            sdf,
            |lw, c| {
                let p = lw.arg(c, 0);
                let rows = lw.argf(c, 1);
                let cols = lw.argf(c, 2);
                let off = lw.argf(c, 3);
                let gap = lw.argf(c, 4);
                let y = lw.mul(p.y(), rows);
                let r = lw.floor(y);
                let ly = lw.fract(y);
                let ly = lw.addc(ly, -0.5);
                let xs = lw.mul(p.x(), cols);
                let sh = lw.mul(off, r);
                let x = lw.add(xs, sh);
                let lx = lw.fract(x);
                let lx = lw.addc(lx, -0.5);
                let one = lw.c(1.0);
                let w = lw.div(one, cols);
                let h = lw.div(one, rows);
                let px = lw.mul(lx, w);
                let py = lw.mul(ly, h);
                let hw = lw.mulc(w, 0.5);
                let hh = lw.mulc(h, 0.5);
                let hg = lw.mulc(gap, 0.5);
                let hx = lw.sub(hw, hg);
                let hy = lw.sub(hh, hg);
                V::scalar(box_sdf(lw, px, py, hx, hy))
            },
        ),
        b(
            "gradient_linear",
            Pattern,
            "Linear ramp across the texture through its centre, along direction `angle` (radians), in [0, 1].",
            vec![puv(), num("angle", K::Float, 0.0)],
            float,
            |lw, c| {
                let p = lw.arg(c, 0);
                let a = lw.argf(c, 1);
                let co = lw.un(UnOp::Cos, a);
                let si = lw.un(UnOp::Sin, a);
                let x = lw.addc(p.x(), -0.5);
                let y = lw.addc(p.y(), -0.5);
                let d = lw.dot(V::from_slice(&[x, y]), V::from_slice(&[co, si]));
                let t = lw.addc(d, 0.5);
                V::scalar(lw.clamp01(t))
            },
        ),
        b(
            "gradient_radial",
            Pattern,
            "Radial ramp: 0 at `center`, 1 at `radius` and beyond.",
            vec![puv(), num("center", K::Vec2, 0.5), num("radius", K::Float, 0.5)],
            float,
            |lw, c| {
                let p = lw.arg(c, 0);
                let ctr = lw.arg(c, 1);
                let r = lw.argf(c, 2);
                let dx = lw.sub(p.x(), ctr.x());
                let dy = lw.sub(p.y(), ctr.y());
                let l = lw.length2(dx, dy);
                let t = lw.div(l, r);
                V::scalar(lw.clamp01(t))
            },
        ),
        // ---------------------------------------------------------- sdf primitives
        b(
            "circle",
            SdfPrimitive,
            "Circle of radius `r` centred at the origin of `p` (e.g. `circle(uv - 0.5, 0.3)`).",
            vec![req("p", K::Vec2), num("r", K::Float, 0.25)],
            sdf,
            |lw, c| {
                let p = lw.arg(c, 0);
                let r = lw.argf(c, 1);
                let l = lw.length2(p.x(), p.y());
                V::scalar(lw.sub(l, r))
            },
        ),
        b(
            "box",
            SdfPrimitive,
            "Axis-aligned box of full extent `size` centred at the origin of `p`.",
            vec![req("p", K::Vec2), num("size", K::Vec2, 0.5)],
            sdf,
            |lw, c| {
                let p = lw.arg(c, 0);
                let s = lw.arg(c, 1);
                let hx = lw.mulc(s.x(), 0.5);
                let hy = lw.mulc(s.y(), 0.5);
                V::scalar(box_sdf(lw, p.x(), p.y(), hx, hy))
            },
        ),
        b(
            "segment",
            SdfPrimitive,
            "Distance to the line segment from `a` to `b` (use `round`/`onion` for thickness).",
            vec![req("p", K::Vec2), req("a", K::Vec2), req("b", K::Vec2)],
            sdf,
            |lw, c| {
                let p = lw.arg(c, 0);
                let a = lw.arg(c, 1);
                let bb = lw.arg(c, 2);
                let pa = lw.vzip(p, a, |lw, x, y| lw.sub(x, y));
                let ba = lw.vzip(bb, a, |lw, x, y| lw.sub(x, y));
                let num_ = lw.dot(pa, ba);
                let den = lw.dot(ba, ba);
                let h = lw.div(num_, den);
                let h = lw.clamp01(h);
                let dx = lw.mul(ba.x(), h);
                let dy = lw.mul(ba.y(), h);
                let qx = lw.sub(pa.x(), dx);
                let qy = lw.sub(pa.y(), dy);
                V::scalar(lw.length2(qx, qy))
            },
        ),
        b(
            "ngon",
            SdfPrimitive,
            "Regular polygon with `n` sides and circumradius `r`, centred at the origin of `p`.",
            vec![
                req("p", K::Vec2),
                num("r", K::Float, 0.25),
                num("n", K::ConstInt, 6.0),
            ],
            sdf,
            |lw, c| {
                let p = lw.arg(c, 0);
                let r = lw.argf(c, 1);
                let n = lw.konst(c, 2).unwrap_or(6.0).max(3.0);
                let an = std::f64::consts::PI / n;
                let (acx, acy) = (an.cos() as f32, an.sin() as f32);
                let at = lw.bin(BinOp::Atan2, p.x(), p.y());
                let period = lw.c((2.0 * an) as f32);
                let m = lw.bin(BinOp::Mod, at, period);
                let bn = lw.addc(m, -an as f32);
                let len = lw.length2(p.x(), p.y());
                let cb = lw.un(UnOp::Cos, bn);
                let sb = lw.un(UnOp::Sin, bn);
                let sb = lw.abs(sb);
                let qx = lw.mul(len, cb);
                let qy = lw.mul(len, sb);
                let rx = lw.mulc(r, acx);
                let ry = lw.mulc(r, acy);
                let qx = lw.sub(qx, rx);
                let qy = lw.sub(qy, ry);
                let nqy = lw.neg(qy);
                let z = lw.c(0.0);
                let cl = lw.clamp(nqy, z, ry);
                let qy = lw.add(qy, cl);
                let l = lw.length2(qx, qy);
                let sg = lw.un(UnOp::Sign, qx);
                V::scalar(lw.mul(l, sg))
            },
        ),
        // ---------------------------------------------------------- sdf operators
        b(
            "union",
            SdfOperator,
            "Union of two shapes: min(a, b).",
            vec![req("a", K::Sdf), req("b", K::Sdf)],
            sdf,
            |lw, c| {
                let a = lw.argf(c, 0);
                let bb = lw.argf(c, 1);
                V::scalar(lw.min(a, bb))
            },
        ),
        b(
            "intersect",
            SdfOperator,
            "Intersection of two shapes: max(a, b).",
            vec![req("a", K::Sdf), req("b", K::Sdf)],
            sdf,
            |lw, c| {
                let a = lw.argf(c, 0);
                let bb = lw.argf(c, 1);
                V::scalar(lw.max(a, bb))
            },
        ),
        b(
            "subtract",
            SdfOperator,
            "Shape `a` with `b` cut out: max(a, -b).",
            vec![req("a", K::Sdf), req("b", K::Sdf)],
            sdf,
            |lw, c| {
                let a = lw.argf(c, 0);
                let bb = lw.argf(c, 1);
                let nb = lw.neg(bb);
                V::scalar(lw.max(a, nb))
            },
        ),
        b(
            "smooth_union",
            SdfOperator,
            "Union with a smooth blend of radius `k`.",
            vec![req("a", K::Sdf), req("b", K::Sdf), num("k", K::Float, 0.05)],
            sdf,
            |lw, c| {
                let (a, bb, k) = (lw.argf(c, 0), lw.argf(c, 1), lw.argf(c, 2));
                V::scalar(smooth_k(lw, a, bb, k, 0))
            },
        ),
        b(
            "smooth_intersect",
            SdfOperator,
            "Intersection with a smooth blend of radius `k`.",
            vec![req("a", K::Sdf), req("b", K::Sdf), num("k", K::Float, 0.05)],
            sdf,
            |lw, c| {
                let (a, bb, k) = (lw.argf(c, 0), lw.argf(c, 1), lw.argf(c, 2));
                V::scalar(smooth_k(lw, a, bb, k, 1))
            },
        ),
        b(
            "smooth_subtract",
            SdfOperator,
            "`a` minus `b` with a smooth blend of radius `k`.",
            vec![req("a", K::Sdf), req("b", K::Sdf), num("k", K::Float, 0.05)],
            sdf,
            |lw, c| {
                let (a, bb, k) = (lw.argf(c, 0), lw.argf(c, 1), lw.argf(c, 2));
                V::scalar(smooth_k(lw, a, bb, k, 2))
            },
        ),
        // `round` is overloaded: on an sdf it rounds corners, otherwise it is the math function.
        b(
            "round",
            SdfOperator,
            "On an `sdf`: grow the shape by `r`, rounding its corners (s - r). On numbers: round to the nearest integer (half to even).",
            vec![req("s", K::Sdf), req("r", K::Float)],
            sdf,
            |lw, c| {
                let s = lw.argf(c, 0);
                let r = lw.argf(c, 1);
                V::scalar(lw.sub(s, r))
            },
        ),
        b(
            "onion",
            SdfOperator,
            "Hollow out a shape into a shell of thickness `w`: |s| - w/2.",
            vec![req("s", K::Sdf), num("w", K::Float, 0.01)],
            sdf,
            |lw, c| {
                let s = lw.argf(c, 0);
                let w = lw.argf(c, 1);
                let a = lw.abs(s);
                let hw = lw.mulc(w, 0.5);
                V::scalar(lw.sub(a, hw))
            },
        ),
        b(
            "wrap",
            SdfOperator,
            "Make a shape tile: the minimum over its 3×3 neighbour copies `s.at(uv + k)`.",
            vec![req("s", K::SdfField)],
            sdf,
            |lw, c| {
                let s = lw.arg_expr(c, 0);
                let mut acc: Option<Reg> = None;
                for dy in [-1.0f32, 0.0, 1.0] {
                    for dx in [-1.0f32, 0.0, 1.0] {
                        let d = sample_offset(lw, s, dx, dy);
                        acc = Some(match acc {
                            None => d,
                            Some(a) => lw.min(a, d),
                        });
                    }
                }
                V::scalar(acc.unwrap())
            },
        ),
        b(
            "as_sdf",
            SdfOperator,
            "Treat a number as a signed distance.",
            vec![req("x", K::Float)],
            sdf,
            |lw, c| lw.arg(c, 0),
        ),
        // ---------------------------------------------------------- sdf -> mask
        b(
            "fill",
            SdfMask,
            "Mask of the inside of a shape: 1 inside, 0 outside, with an edge softened over ±`soft`.",
            vec![req("s", K::Sdf), num("soft", K::Float, 0.0)],
            float,
            |lw, c| {
                let s = lw.argf(c, 0);
                let soft = lw.argf(c, 1);
                let k = lw.konst(c, 1);
                V::scalar(fill(lw, s, soft, k))
            },
        ),
        b(
            "outline",
            SdfMask,
            "Mask of a line of `width` along the shape's edge.",
            vec![req("s", K::Sdf), num("width", K::Float, 0.01), num("soft", K::Float, 0.0)],
            float,
            |lw, c| {
                let s = lw.argf(c, 0);
                let w = lw.argf(c, 1);
                let soft = lw.argf(c, 2);
                let k = lw.konst(c, 2);
                let a = lw.abs(s);
                let hw = lw.mulc(w, 0.5);
                let d = lw.sub(a, hw);
                V::scalar(fill(lw, d, soft, k))
            },
        ),
        // ---------------------------------------------------------- adjust
        b(
            "remap",
            Adjust,
            "Linearly map [in_lo, in_hi] to [out_lo, out_hi] (not clamped).",
            vec![
                req("x", K::Generic),
                num("in_lo", K::Generic, 0.0),
                num("in_hi", K::Generic, 1.0),
                num("out_lo", K::Generic, 0.0),
                num("out_hi", K::Generic, 1.0),
            ],
            Ret::Value,
            |lw, c| {
                let x = lw.arg(c, 0);
                let a = lw.arg(c, 1);
                let bb = lw.arg(c, 2);
                let oa = lw.arg(c, 3);
                let ob = lw.arg(c, 4);
                let num_ = lw.vzip(x, a, |lw, x, a| lw.sub(x, a));
                let den = lw.vzip(bb, a, |lw, b, a| lw.sub(b, a));
                let t = lw.vzip(num_, den, |lw, n, d| lw.div(n, d));
                lw.vzip3(oa, ob, t, |lw, a, b, t| lw.mix(a, b, t))
            },
        ),
        b(
            "invert",
            Adjust,
            "1 - x (colours keep their alpha).",
            vec![req("x", K::Generic)],
            Ret::Value,
            |lw, c| {
                let x = lw.arg(c, 0);
                let keep_alpha = c.t == Type::Color;
                let mut r = [0; 4];
                for (i, slot) in r.iter_mut().enumerate().take(x.len()) {
                    *slot = if keep_alpha && i == 3 {
                        x.r[3]
                    } else {
                        lw.rsubc(1.0, x.r[i])
                    };
                }
                V::from_slice(&r[..x.len()])
            },
        ),
        b(
            "posterize",
            Adjust,
            "Quantise to `steps` evenly spaced levels in [0, 1].",
            vec![req("x", K::Generic), num("steps", K::Float, 4.0)],
            Ret::Value,
            |lw, c| {
                let x = lw.arg(c, 0);
                let s = lw.argf(c, 1);
                let sm1 = lw.addc(s, -1.0);
                lw.vmap(x, |lw, r| {
                    let m = lw.mul(r, sm1);
                    let q = lw.un(UnOp::Round, m);
                    lw.div(q, sm1)
                })
            },
        ),
        b(
            "levels",
            Adjust,
            "Photoshop-style levels: clamp to [in_lo, in_hi], apply `gamma`, map to [out_lo, out_hi].",
            vec![
                req("x", K::Generic),
                num("in_lo", K::Float, 0.0),
                num("in_hi", K::Float, 1.0),
                num("gamma", K::Float, 1.0),
                num("out_lo", K::Float, 0.0),
                num("out_hi", K::Float, 1.0),
            ],
            Ret::Value,
            |lw, c| {
                let x = lw.arg(c, 0);
                let (a, bb, g, oa, ob) = (
                    lw.argf(c, 1),
                    lw.argf(c, 2),
                    lw.argf(c, 3),
                    lw.argf(c, 4),
                    lw.argf(c, 5),
                );
                let one = lw.c(1.0);
                let ig = lw.div(one, g);
                let den = lw.sub(bb, a);
                lw.vmap(x, |lw, r| {
                    let n = lw.sub(r, a);
                    let t = lw.div(n, den);
                    let t = lw.clamp01(t);
                    let t = lw.bin(BinOp::Pow, t, ig);
                    lw.mix(oa, ob, t)
                })
            },
        ),
        b(
            "blend",
            Adjust,
            "Blend layer `b` over base `a` with a blend `mode`, mixed by `opacity`.",
            vec![
                req("a", K::Generic),
                req("b", K::Generic),
                p("mode", K::Enum(BLEND_MODES), Dflt::Enum("normal")),
                num("opacity", K::Float, 1.0),
            ],
            Ret::Value,
            |lw, c| {
                let a = lw.arg(c, 0);
                let bb = lw.arg(c, 1);
                let mode = lw.enum_arg(c, 2);
                let op = lw.argf(c, 3);
                let f = lw.vzip(a, bb, |lw, x, y| match mode {
                    "multiply" => lw.mul(x, y),
                    "screen" => {
                        let ox = lw.rsubc(1.0, x);
                        let oy = lw.rsubc(1.0, y);
                        let m = lw.mul(ox, oy);
                        lw.rsubc(1.0, m)
                    }
                    "overlay" => {
                        let xy = lw.mul(x, y);
                        let lo = lw.mulc(xy, 2.0);
                        let ox = lw.rsubc(1.0, x);
                        let oy = lw.rsubc(1.0, y);
                        let m = lw.mul(ox, oy);
                        let m2 = lw.mulc(m, 2.0);
                        let hi = lw.rsubc(1.0, m2);
                        let cond = lw.rsubc(0.5, x);
                        lw.tern(TernOp::Select, cond, lo, hi)
                    }
                    "add" => lw.add(x, y),
                    "subtract" => lw.sub(x, y),
                    "darken" => lw.min(x, y),
                    "lighten" => lw.max(x, y),
                    "difference" => {
                        let d = lw.sub(x, y);
                        lw.abs(d)
                    }
                    _ => y,
                });
                lw.vzip(a, f, |lw, x, y| lw.mix(x, y, op))
            },
        ),
        b(
            "gradient_map",
            Adjust,
            "Map a scalar through a piecewise-linear gradient: `gradient_map(h, [0.0: #000, 1.0: #fff])`. Stops must be in ascending order.",
            vec![req("x", K::Float), req("stops", K::Stops)],
            Ret::Stops,
            |lw, c| {
                let x = lw.argf(c, 0);
                let TArg::Stops(stops) = &c.args[1] else {
                    unreachable!()
                };
                let n = stops
                    .iter()
                    .map(|(_, v)| v.ty.components())
                    .max()
                    .unwrap_or(1);
                let p0 = stops[0].0.clone();
                let v0 = lw.expr(&stops[0].1);
                let mut acc = lw.convert(v0, n);
                let mut prev = lw.expr(&p0).x();
                for (pos, val) in &stops[1..] {
                    let pr = lw.expr(pos).x();
                    let num_ = lw.sub(x, prev);
                    let den = lw.sub(pr, prev);
                    let t = lw.div(num_, den);
                    let t = lw.clamp01(t);
                    let vv = lw.expr(val);
                    let vv = lw.convert(vv, n);
                    acc = lw.vzip(acc, vv, |lw, a, b| lw.mix(a, b, t));
                    prev = pr;
                }
                acc
            },
        ),
        b(
            "grayscale",
            Adjust,
            "Luminance of a colour (Rec. 709 weights); scalars pass through.",
            vec![req("c", K::Generic)],
            float,
            |lw, c| {
                let x = lw.arg(c, 0);
                match x.len() {
                    1 => x,
                    2 => {
                        let s = lw.add(x.r[0], x.r[1]);
                        V::scalar(lw.mulc(s, 0.5))
                    }
                    _ => {
                        let w = [lw.c(0.2126), lw.c(0.7152), lw.c(0.0722)];
                        let rgb = V::from_slice(&x.r[..3]);
                        V::scalar(lw.dot(rgb, V::from_slice(&w)))
                    }
                }
            },
        ),
        b(
            "saturate",
            Adjust,
            "Clamp to [0, 1].",
            vec![req("x", K::Generic)],
            Ret::Value,
            |lw, c| {
                let x = lw.arg(c, 0);
                lw.vmap(x, |lw, r| lw.clamp01(r))
            },
        ),
        // ---------------------------------------------------------- derived
        b(
            "normal_from_height",
            Derived,
            "Tangent-space normal map from a height field by central differences of the function (seamless). OpenGL convention (Y+) unless `flip_y=true`. Encoded to [0, 1].",
            vec![
                req("h", K::FloatField),
                num("strength", K::Float, 1.0),
                num("flip_y", K::ConstInt, 0.0),
            ],
            Ret::Fixed(Type::Vec3),
            |lw, c| {
                let h = lw.arg_expr(c, 0);
                let strength = lw.argf(c, 1);
                let flip = lw.konst(c, 2).unwrap_or(0.0) != 0.0;
                let (ex, ey) = lw.texel;
                let hl = sample_offset(lw, h, -ex, 0.0);
                let hr = sample_offset(lw, h, ex, 0.0);
                let hu = sample_offset(lw, h, 0.0, -ey);
                let hd = sample_offset(lw, h, 0.0, ey);
                let dx = lw.sub(hr, hl);
                let dy = lw.sub(hd, hu);
                // Slopes in uv units, scaled so strength 1 is a moderate bump.
                let k = lw.mulc(strength, 0.01);
                let dhdu = lw.mulc(dx, 1.0 / (2.0 * ex));
                let dhdv = lw.mulc(dy, 1.0 / (2.0 * ey));
                let nx = lw.mul(dhdu, k);
                let nx = lw.neg(nx);
                let ny = lw.mul(dhdv, k);
                let ny = if flip { lw.neg(ny) } else { ny };
                let one = lw.c(1.0);
                let l2 = lw.dot(V::from_slice(&[nx, ny, one]), V::from_slice(&[nx, ny, one]));
                let l = lw.sqrt(l2);
                let n = V::from_slice(&[nx, ny, one]);
                lw.vmap(n, |lw, r| {
                    let d = lw.div(r, l);
                    let h = lw.mulc(d, 0.5);
                    lw.addc(h, 0.5)
                })
            },
        ),
        b(
            "curvature",
            Derived,
            "Curvature from a height field (negative Laplacian): 0.5 is flat, brighter is convex.",
            vec![req("h", K::FloatField), num("scale", K::Float, 1.0)],
            float,
            |lw, c| {
                let h = lw.arg_expr(c, 0);
                let scale = lw.argf(c, 1);
                let (ex, ey) = lw.texel;
                let h0 = sample_offset(lw, h, 0.0, 0.0);
                let hl = sample_offset(lw, h, -ex, 0.0);
                let hr = sample_offset(lw, h, ex, 0.0);
                let hu = sample_offset(lw, h, 0.0, -ey);
                let hd = sample_offset(lw, h, 0.0, ey);
                let sx = lw.add(hl, hr);
                let sy = lw.add(hu, hd);
                let two_h = lw.mulc(h0, 2.0);
                let lx = lw.sub(sx, two_h);
                let ly = lw.sub(sy, two_h);
                let lx = lw.mulc(lx, 1.0 / (ex * ex));
                let ly = lw.mulc(ly, 1.0 / (ey * ey));
                let lap = lw.add(lx, ly);
                let k = lw.mulc(scale, -1.0e-4);
                let t = lw.mul(lap, k);
                let t = lw.addc(t, 0.5);
                V::scalar(lw.clamp01(t))
            },
        ),
        b(
            "ao_from_height",
            Derived,
            "Approximate ambient occlusion from a height field: how much higher the surroundings within `radius` are.",
            vec![
                req("h", K::FloatField),
                num("radius", K::Float, 0.02),
                num("strength", K::Float, 1.0),
            ],
            float,
            |lw, c| {
                let h = lw.arg_expr(c, 0);
                let radius = lw.konst(c, 1).unwrap_or(0.02) as f32;
                let strength = lw.argf(c, 2);
                let h0 = sample_offset(lw, h, 0.0, 0.0);
                let z = lw.c(0.0);
                let mut acc: Option<Reg> = None;
                for ring in [0.5f32, 1.0] {
                    for k in 0..8 {
                        let a = k as f32 * std::f32::consts::FRAC_PI_4 + ring * std::f32::consts::FRAC_PI_8;
                        let (dx, dy) = (libm::cosf(a) * radius * ring, libm::sinf(a) * radius * ring);
                        let hs = sample_offset(lw, h, dx, dy);
                        let d = lw.sub(hs, h0);
                        let d = lw.max(d, z);
                        acc = Some(match acc {
                            None => d,
                            Some(x) => lw.add(x, d),
                        });
                    }
                }
                let mean = lw.mulc(acc.unwrap(), 1.0 / 16.0);
                let s = lw.mul(mean, strength);
                let s = lw.mulc(s, 4.0);
                let t = lw.rsubc(1.0, s);
                V::scalar(lw.clamp01(t))
            },
        ),
        // ---------------------------------------------------------- output
        b(
            "pack",
            Output,
            "Channel packing: four scalar fields into an RGBA (linear) output. Missing channels are 0 (alpha 1).",
            vec![
                num("r", K::Float, 0.0),
                num("g", K::Float, 0.0),
                num("b", K::Float, 0.0),
                num("a", K::Float, 1.0),
            ],
            Ret::Fixed(Type::Vec4),
            |lw, c| {
                let r: Vec<Reg> = (0..4).map(|i| lw.argf(c, i)).collect();
                V::from_slice(&r)
            },
        ),
        b(
            "rgb",
            Output,
            "A colour from linear red, green and blue (alpha 1).",
            vec![req("r", K::Float), req("g", K::Float), req("b", K::Float)],
            Ret::Fixed(Type::Color),
            |lw, c| {
                let mut r: Vec<Reg> = (0..3).map(|i| lw.argf(c, i)).collect();
                r.push(lw.c(1.0));
                V::from_slice(&r)
            },
        ),
        b(
            "rgba",
            Output,
            "A colour from linear red, green, blue and alpha.",
            vec![
                req("r", K::Float),
                req("g", K::Float),
                req("b", K::Float),
                req("a", K::Float),
            ],
            Ret::Fixed(Type::Color),
            |lw, c| {
                let r: Vec<Reg> = (0..4).map(|i| lw.argf(c, i)).collect();
                V::from_slice(&r)
            },
        ),
    ]);
    // ---------------------------------------------------------- math
    let unary: [(&'static str, UnOp, &'static str); 12] = [
        ("abs", UnOp::Abs, "Absolute value."),
        ("floor", UnOp::Floor, "Round down."),
        ("ceil", UnOp::Ceil, "Round up."),
        ("fract", UnOp::Fract, "x - floor(x)."),
        ("sqrt", UnOp::Sqrt, "Square root."),
        ("sin", UnOp::Sin, "Sine (radians)."),
        ("cos", UnOp::Cos, "Cosine (radians)."),
        ("tan", UnOp::Tan, "Tangent (radians)."),
        ("exp", UnOp::Exp, "e^x."),
        ("log", UnOp::Log, "Natural logarithm."),
        ("sign", UnOp::Sign, "-1, 0 or 1."),
        ("round", UnOp::Round, ""),
    ];
    for (name, op, doc) in unary {
        let doc = if doc.is_empty() {
            "Round to the nearest integer (half to even). On an `sdf` with `r`: see the sdf operator."
        } else {
            doc
        };
        v.push(b(
            name,
            Math,
            doc,
            vec![req("x", K::Generic)],
            Ret::Value,
            un_generic(op),
        ));
    }
    v.extend([
        b(
            "min",
            Math,
            "Component-wise minimum (on two sdfs: union).",
            vec![req("a", K::Generic), req("b", K::Generic)],
            Ret::Generic,
            |lw, c| {
                let a = lw.arg(c, 0);
                let bb = lw.arg(c, 1);
                lw.vzip(a, bb, |lw, x, y| lw.min(x, y))
            },
        ),
        b(
            "max",
            Math,
            "Component-wise maximum (on two sdfs: intersection).",
            vec![req("a", K::Generic), req("b", K::Generic)],
            Ret::Generic,
            |lw, c| {
                let a = lw.arg(c, 0);
                let bb = lw.arg(c, 1);
                lw.vzip(a, bb, |lw, x, y| lw.max(x, y))
            },
        ),
        b(
            "clamp",
            Math,
            "min(max(x, lo), hi).",
            vec![req("x", K::Generic), num("lo", K::Generic, 0.0), num("hi", K::Generic, 1.0)],
            Ret::Value,
            |lw, c| {
                let (x, lo, hi) = (lw.arg(c, 0), lw.arg(c, 1), lw.arg(c, 2));
                lw.vzip3(x, lo, hi, |lw, a, b, c| lw.clamp(a, b, c))
            },
        ),
        b(
            "mix",
            Math,
            "Linear interpolation a + (b - a) * t.",
            vec![req("a", K::Generic), req("b", K::Generic), req("t", K::Generic)],
            Ret::Value,
            |lw, c| {
                let (a, bb, t) = (lw.arg(c, 0), lw.arg(c, 1), lw.arg(c, 2));
                lw.vzip3(a, bb, t, |lw, a, b, t| lw.mix(a, b, t))
            },
        ),
        b(
            "smoothstep",
            Math,
            "Hermite step of x between e0 and e1 (x first, so it pipes: `h |> smoothstep(0.2, 0.8)`). Defined for e0 > e1 too.",
            vec![req("x", K::Generic), req("e0", K::Generic), req("e1", K::Generic)],
            Ret::Value,
            |lw, c| {
                let (x, e0, e1) = (lw.arg(c, 0), lw.arg(c, 1), lw.arg(c, 2));
                lw.vzip3(x, e0, e1, |lw, x, a, b| lw.tern(TernOp::Smoothstep, a, b, x))
            },
        ),
        b(
            "step",
            Math,
            "1 where x >= edge, else 0 (x first, so it pipes).",
            vec![req("x", K::Generic), req("edge", K::Generic)],
            Ret::Value,
            |lw, c| {
                let (x, e) = (lw.arg(c, 0), lw.arg(c, 1));
                lw.vzip(x, e, |lw, x, e| lw.bin(BinOp::Step, e, x))
            },
        ),
        b(
            "pow",
            Math,
            "x raised to y.",
            vec![req("x", K::Generic), req("y", K::Generic)],
            Ret::Value,
            |lw, c| {
                let (x, y) = (lw.arg(c, 0), lw.arg(c, 1));
                lw.vzip(x, y, |lw, x, y| lw.bin(BinOp::Pow, x, y))
            },
        ),
        b(
            "atan2",
            Math,
            "Angle of (x, y) in radians.",
            vec![req("y", K::Generic), req("x", K::Generic)],
            Ret::Value,
            |lw, c| {
                let (y, x) = (lw.arg(c, 0), lw.arg(c, 1));
                lw.vzip(y, x, |lw, y, x| lw.bin(BinOp::Atan2, y, x))
            },
        ),
        b(
            "mod",
            Math,
            "x - y * floor(x / y) (result has the sign of y).",
            vec![req("x", K::Generic), req("y", K::Generic)],
            Ret::Value,
            |lw, c| {
                let (x, y) = (lw.arg(c, 0), lw.arg(c, 1));
                lw.vzip(x, y, |lw, x, y| lw.bin(BinOp::Mod, x, y))
            },
        ),
        b(
            "length",
            Math,
            "Euclidean length of a vector.",
            vec![req("v", K::Generic)],
            float,
            |lw, c| {
                let v = lw.arg(c, 0);
                let d = lw.dot(v, v);
                V::scalar(lw.sqrt(d))
            },
        ),
        b(
            "distance",
            Math,
            "length(a - b).",
            vec![req("a", K::Generic), req("b", K::Generic)],
            float,
            |lw, c| {
                let (a, bb) = (lw.arg(c, 0), lw.arg(c, 1));
                let d = lw.vzip(a, bb, |lw, x, y| lw.sub(x, y));
                let dd = lw.dot(d, d);
                V::scalar(lw.sqrt(dd))
            },
        ),
        b(
            "dot",
            Math,
            "Dot product.",
            vec![req("a", K::Generic), req("b", K::Generic)],
            float,
            |lw, c| {
                let (a, bb) = (lw.arg(c, 0), lw.arg(c, 1));
                V::scalar(lw.dot(a, bb))
            },
        ),
        b(
            "normalize",
            Math,
            "v / length(v).",
            vec![req("v", K::Generic)],
            Ret::Value,
            |lw, c| {
                let v = lw.arg(c, 0);
                let d = lw.dot(v, v);
                let l = lw.sqrt(d);
                lw.vmap(v, |lw, r| lw.div(r, l))
            },
        ),
        b(
            "vec2",
            Math,
            "Build a vec2.",
            vec![req("x", K::Float), req("y", K::Float)],
            vec2,
            |lw, c| {
                let r = [lw.argf(c, 0), lw.argf(c, 1)];
                V::from_slice(&r)
            },
        ),
        b(
            "vec3",
            Math,
            "Build a vec3.",
            vec![req("x", K::Float), req("y", K::Float), req("z", K::Float)],
            Ret::Fixed(Type::Vec3),
            |lw, c| {
                let r = [lw.argf(c, 0), lw.argf(c, 1), lw.argf(c, 2)];
                V::from_slice(&r)
            },
        ),
        b(
            "vec4",
            Math,
            "Build a vec4.",
            vec![req("x", K::Float), req("y", K::Float), req("z", K::Float), req("w", K::Float)],
            Ret::Fixed(Type::Vec4),
            |lw, c| {
                let r = [lw.argf(c, 0), lw.argf(c, 1), lw.argf(c, 2), lw.argf(c, 3)];
                V::from_slice(&r)
            },
        ),
    ]);
    // Keep overloads contiguous, most specific first (the sdf `round` precedes the math one).
    let mut out: Vec<Builtin> = Vec::with_capacity(v.len());
    for b in v {
        if let Some(pos) = out.iter().rposition(|x| x.name == b.name) {
            out.insert(pos + 1, b);
        } else {
            out.push(b);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overloads_are_contiguous() {
        let names: Vec<&str> = CATALOGUE.iter().map(|b| b.name).collect();
        let r: Vec<usize> = names
            .iter()
            .enumerate()
            .filter(|(_, n)| **n == "round")
            .map(|(i, _)| i)
            .collect();
        assert_eq!(r.len(), 2);
        assert_eq!(r[1], r[0] + 1);
        assert_eq!(CATALOGUE[r[0]].params[0].kind, Kind::Sdf);
    }

    #[test]
    fn signatures_render() {
        let f = lookup("fbm")[0];
        assert!(
            f.signature()
                .starts_with("fbm(p: vec2 = uv, freq: float = 4")
        );
    }
}
