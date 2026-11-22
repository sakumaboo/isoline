//! WGSL code generation: a fixed prelude plus one compute entry point that
//! evaluates the whole program per pixel and writes every output channel into
//! one planar `array<f32>` storage buffer.

use std::fmt::Write as _;

use isoline_core::ir::fmt_f32;
use isoline_core::{BinOp, Intrinsic, Op, Program, TernOp, UnOp};

pub const PRELUDE: &str = include_str!("prelude.wgsl");

pub const WORKGROUP: u32 = 8;

/// Byte size of the fixed head of the uniform block (`Params` below).
pub const PARAMS_SIZE: u64 = 32;

/// Byte size of the whole uniform block for `program`: the fixed head, then
/// its uniform slots ([`isoline_core::Op::Param`]) packed four to a `vec4`
/// (std140: an array element in the uniform address space is 16-byte aligned).
pub fn params_size(program: &Program) -> u64 {
    PARAMS_SIZE + 16 * program.uniforms.len().div_ceil(4) as u64
}

/// The uniform block's bytes for one band: the head, then the slots.
pub fn params_bytes(program: &Program, width: u32, height: u32, y0: u32, rows: u32) -> Vec<u8> {
    let mut b = Vec::with_capacity(params_size(program) as usize);
    for v in [width, height, y0, rows] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    for v in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    for v in &program.uniforms {
        b.extend_from_slice(&v.to_le_bytes());
    }
    b.resize(params_size(program) as usize, 0);
    b
}

/// Generate the complete WGSL module for `program`. It depends only on the
/// program's structure, never on its uniform values, so programs that differ
/// only in those share one module and one pipeline (docs/DESIGN.md §8.1).
pub fn generate(program: &Program) -> String {
    let mut s = String::with_capacity(PRELUDE.len() + program.ops.len() * 48);
    s.push_str(PRELUDE);
    s.push_str(
        "
// ---- generated ---------------------------------------------------------------

struct Params {
    width: u32,
    height: u32,
    y0: u32,
    rows: u32,
    // Non-finite constants cannot be WGSL literals; the host passes them in.
    nan: f32,
    pinf: f32,
    ninf: f32,
    _pad: f32,
",
    );
    let n = program.uniforms.len().div_ceil(4);
    if n > 0 {
        let _ = writeln!(s, "    // Uniform slots (params), four to a vec4.");
        let _ = writeln!(s, "    u: array<vec4<f32>, {n}>,");
    }
    s.push_str(
        "}

@group(0) @binding(0) var<uniform> P: Params;
@group(0) @binding(1) var<storage, read_write> out_buf: array<f32>;

@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= P.width || gid.y >= P.rows) { return; }
    let y = P.y0 + gid.y;
    let plane = P.width * P.rows;
    let idx = gid.y * P.width + gid.x;
",
    );
    for (i, op) in program.ops.iter().enumerate() {
        let _ = write!(s, "    let r{i} = ");
        match *op {
            Op::Const(c) => s.push_str(&literal(c)),
            Op::Param(k) => {
                let _ = write!(s, "P.u[{}u][{}u]", k / 4, k % 4);
            }
            Op::CoordU => s.push_str("(f32(gid.x) + 0.5) / f32(P.width)"),
            Op::CoordV => s.push_str("(f32(y) + 0.5) / f32(P.height)"),
            Op::Un(o, a) => {
                let _ = match o {
                    UnOp::Neg => write!(s, "-r{a}"),
                    UnOp::Fract => write!(s, "i_fract(r{a})"),
                    UnOp::Sign => write!(s, "i_sign(r{a})"),
                    _ => write!(s, "{}(r{a})", un_name(o)),
                };
            }
            Op::Bin(o, a, b) => {
                let _ = match o {
                    BinOp::Add => write!(s, "r{a} + r{b}"),
                    BinOp::Sub => write!(s, "r{a} - r{b}"),
                    BinOp::Mul => write!(s, "r{a} * r{b}"),
                    BinOp::Div => write!(s, "r{a} / r{b}"),
                    BinOp::Min => write!(s, "i_min(r{a}, r{b})"),
                    BinOp::Max => write!(s, "i_max(r{a}, r{b})"),
                    BinOp::Pow => write!(s, "pow(r{a}, r{b})"),
                    BinOp::Atan2 => write!(s, "atan2(r{a}, r{b})"),
                    BinOp::Mod => write!(s, "i_mod(r{a}, r{b})"),
                    BinOp::Step => write!(s, "i_step(r{a}, r{b})"),
                };
            }
            Op::Tern(o, a, b, c) => {
                let _ = match o {
                    TernOp::Clamp => write!(s, "i_clamp(r{a}, r{b}, r{c})"),
                    TernOp::Mix => write!(s, "i_mix(r{a}, r{b}, r{c})"),
                    TernOp::Smoothstep => write!(s, "i_smoothstep(r{a}, r{b}, r{c})"),
                    TernOp::Select => write!(s, "select(r{c}, r{b}, r{a} > 0.0)"),
                };
            }
            Op::Intr(f, args) => {
                let a: Vec<String> = args[..f.arity()].iter().map(|r| format!("r{r}")).collect();
                let a = a.join(", ");
                let _ = match f {
                    Intrinsic::Hash => write!(s, "n_hash({a})"),
                    Intrinsic::Value => write!(s, "n_value({a})"),
                    Intrinsic::Perlin => write!(s, "n_perlin({a})"),
                    Intrinsic::Simplex => write!(s, "n_simplex({a})"),
                    Intrinsic::WorleyF1 => write!(s, "n_worley({a}).x"),
                    Intrinsic::WorleyF2 => write!(s, "n_worley({a}).y"),
                };
            }
            // Pass reads need GPU stages and textures (#76); `Gpu::bake`
            // refuses such programs before generating code.
            Op::Sample { .. } | Op::Load { .. } => {
                unimplemented!("WGSL for pass reads (Sample/Load) is not implemented yet")
            }
        }
        s.push_str(";\n");
    }
    let mut ch = 0;
    for o in &program.outputs {
        let _ = writeln!(s, "    // out {}: {}", o.name, o.ty);
        for r in &o.regs {
            let _ = writeln!(s, "    out_buf[{ch}u * plane + idx] = r{r};");
            ch += 1;
        }
    }
    s.push_str("}\n");
    s
}

fn literal(c: f32) -> String {
    if c.is_nan() {
        "P.nan".into()
    } else if c == f32::INFINITY {
        "P.pinf".into()
    } else if c == f32::NEG_INFINITY {
        "P.ninf".into()
    } else {
        // `f` suffix: parsed directly as f32, so the round-trip text is exact.
        format!("{}f", fmt_f32(c))
    }
}

fn un_name(o: UnOp) -> &'static str {
    match o {
        UnOp::Abs => "abs",
        UnOp::Floor => "floor",
        UnOp::Ceil => "ceil",
        UnOp::Round => "round",
        UnOp::Trunc => "trunc",
        UnOp::Sqrt => "sqrt",
        UnOp::Sin => "sin",
        UnOp::Cos => "cos",
        UnOp::Tan => "tan",
        UnOp::Exp => "exp",
        UnOp::Log => "log",
        UnOp::Neg | UnOp::Fract | UnOp::Sign => unreachable!(),
    }
}
