//! WGSL code generation: a fixed prelude plus one compute entry point that
//! evaluates the whole program per pixel and writes every output channel into
//! one planar `array<f32>` storage buffer.
//!
//! **Stages** (docs/design/passes.md). A [`Staged`] program gives one shader
//! per stage ([`generate_stage`]). A pass stage writes its single output into
//! a storage texture ([`Target::Texture`]) at every texel of the pass grid;
//! the main stage writes the output buffer in row bands as above. A stage
//! that reads passes binds each one as a `texture_2d<f32>` (binding
//! [`FIRST_TEXTURE`] onwards, in pass order) and reads it with the helpers in
//! `sample.wgsl`, which mirror [`isoline_core::sample`]. A stage that reads no
//! pass is generated exactly as a single-stage program is. An operator pass
//! (`blur`, `distance_transform`, an erosion step, docs/design/passes.md) runs a fixed kernel
//! instead ([`kernel_source`]), with its own small uniform block
//! ([`kernel_params`]).

use std::fmt::Write as _;

use isoline_core::erosion::{DAMP, DEPTH, DRY, MAX_SPEED, MIN_TILT, PIPE, STEP_STRIDE};
use isoline_core::ir::fmt_f32;
use isoline_core::kernel::{EDT_FAR, EDT_NONE, EDT_NONE_SQ, blur_px, blur_weights, edt_shift};
use isoline_core::{
    Addr, Axis, BinOp, HydraulicStage, Intrinsic, Op, Pass, PassId, PassKind, Program, Staged,
    TernOp, ThermalStage, UnOp,
};

pub const PRELUDE: &str = include_str!("prelude.wgsl");

/// Helpers for pass reads, appended after the prelude in stages that read one.
pub const SAMPLE: &str = include_str!("sample.wgsl");

/// The binding of the first sampled pass texture; each further pass read
/// takes the next binding.
pub const FIRST_TEXTURE: u32 = 2;

/// Where a stage writes its results (binding 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    /// The planar output buffer, in row bands (the main stage).
    Buffer,
    /// The storage texture of a pass with this many channels (1–4).
    Texture { channels: u8 },
}

/// The WGSL texel format of a pass texture with `channels` channels:
/// `r32float` for one, else `rgba32float` with the unused channels zero
/// (docs/design/passes.md).
pub fn format_name(channels: u8) -> &'static str {
    if channels == 1 {
        "r32float"
    } else {
        "rgba32float"
    }
}

/// One shader per stage of `staged`: pass `k` at index `k`, then `main`.
/// An image input has no shader (its texture is uploaded); its entry is a
/// one-line comment saying so.
pub fn generate_staged(staged: &Staged) -> Vec<String> {
    let mut v: Vec<String> = staged
        .passes
        .iter()
        .map(|p| match &p.kind {
            PassKind::Eval(prog) => {
                let target = Target::Texture {
                    channels: p.channels,
                };
                generate_stage(prog, target, &staged.passes)
            }
            PassKind::Image(img) => format!(
                "// image {:?} ({}×{}): uploaded as rgba32float, no shader\n",
                img.name, img.width, img.height
            ),
            _ => {
                let (src, entry) = kernel_source(p).expect("an operator pass");
                format!("// kernel `{}`: entry point `{entry}`\n{src}", p.describe())
            }
        })
        .collect();
    v.push(generate_stage(&staged.main, Target::Buffer, &staged.passes));
    v
}

pub const WORKGROUP: u32 = 8;

/// The workgroup width of the distance transform's column stage (one
/// invocation per column).
pub const COLUMN_WORKGROUP: u32 = 64;

/// The shared head of every operator kernel: its uniform block `K`, output
/// texture and input texture.
pub const KERNELS: &str = include_str!("kernels.wgsl");
const KERNEL_BLUR: &str = include_str!("kernel_blur.wgsl");
const KERNEL_EDT: &str = include_str!("kernel_edt.wgsl");

/// The shared head of the erosion kernels: their uniform block `E`, output
/// texture, state texture and addressing helpers.
const KERNEL_EROSION: &str = include_str!("kernel_erosion.wgsl");
const KERNEL_THERMAL: &str = include_str!("kernel_thermal.wgsl");
const KERNEL_HYDRAULIC: &str = include_str!("kernel_hydraulic.wgsl");

/// Byte size of a kernel's uniform block (`Kp` in `kernels.wgsl`, `Ep` in
/// `kernel_erosion.wgsl`).
pub const KERNEL_PARAMS_SIZE: u64 = 48;
pub const EROSION_PARAMS_SIZE: u64 = 64;

/// How many textures an operator pass binds (from binding [`FIRST_TEXTURE`]):
/// two for a hydraulic step (the state and the flux; the state twice before
/// the first step), else one.
pub fn kernel_textures(pass: &Pass) -> u32 {
    match pass.kind {
        PassKind::Hydraulic { .. } => 2,
        _ => 1,
    }
}

/// The WGSL module of an operator pass and the name of its entry point, or
/// `None` for a pointwise or image pass. It depends only on the kernel and
/// the pass's channel count; sizes, radius and threshold are uniforms.
pub fn kernel_source(pass: &Pass) -> Option<(String, &'static str)> {
    let (body, entry) = match pass.kind {
        PassKind::Blur { .. } => (KERNEL_BLUR, "main"),
        PassKind::EdtColumns { .. } => (KERNEL_EDT, "columns"),
        PassKind::EdtRows { .. } => (KERNEL_EDT, "rows"),
        PassKind::Thermal { stage, .. } => {
            let entry = match stage {
                ThermalStage::Outflow => "thermal_outflow",
                ThermalStage::Apply => "thermal_apply",
            };
            return Some((erosion_source(KERNEL_THERMAL, pass.channels), entry));
        }
        PassKind::Hydraulic { stage, .. } => {
            let entry = match stage {
                HydraulicStage::Flux => "hydraulic_flux",
                HydraulicStage::Erode => "hydraulic_erode",
                HydraulicStage::Advect => "hydraulic_advect",
            };
            return Some((erosion_source(KERNEL_HYDRAULIC, pass.channels), entry));
        }
        PassKind::Eval(_) | PassKind::Image(_) => return None,
    };
    let src = format!("{KERNELS}{body}")
        .replace("$FORMAT", format_name(pass.channels))
        .replace("$NONE_SQ", &literal(EDT_NONE_SQ))
        .replace("$NONE", &literal(EDT_NONE))
        .replace("$FAR", &literal(EDT_FAR));
    Some((src, entry))
}

/// An erosion kernel module: the shared head, then `body`, with the
/// format and the constants of [`isoline_core::erosion`] substituted.
fn erosion_source(body: &str, channels: u8) -> String {
    format!("{KERNEL_EROSION}{body}")
        .replace("$FORMAT", format_name(channels))
        .replace("$STRIDE", &format!("{STEP_STRIDE:#x}u"))
        .replace("$PIPE", &literal(PIPE))
        .replace("$DAMP", &literal(DAMP))
        .replace("$DEPTH", &literal(DEPTH))
        .replace("$MIN_TILT", &literal(MIN_TILT))
        .replace("$MAX_SPEED", &literal(MAX_SPEED))
        .replace("$DRY", &literal(DRY))
}

/// The tap weights of a blur pass on a `w × h` grid (its weights buffer),
/// or `None` for another pass. `uniforms` are the stages' uniform slots.
pub fn kernel_weights(pass: &Pass, w: u32, h: u32, uniforms: &[f32]) -> Option<Vec<f32>> {
    let PassKind::Blur {
        axis, kind, radius, ..
    } = pass.kind
    else {
        return None;
    };
    let n = if axis == Axis::X { w } else { h };
    Some(blur_weights(kind, blur_px(radius.value(uniforms), n)))
}

/// The bytes of a kernel's uniform block for an operator pass on a `w × h`
/// grid. `uniforms` are the stages' uniform slots.
pub fn kernel_params(pass: &Pass, w: u32, h: u32, uniforms: &[f32]) -> Vec<u8> {
    let wrap = (pass.addr == Addr::Wrap) as u32;
    let erosion = match &pass.kind {
        PassKind::Thermal { args, .. } => {
            let t = args.constants(uniforms, w, h);
            Some((
                [0, 0, 0],
                [t.thr[0], t.thr[1], t.thr[2], t.rate_half],
                [0.0; 4],
            ))
        }
        PassKind::Hydraulic {
            flux, step, args, ..
        } => {
            let p = args.constants(uniforms, w, h);
            Some((
                [*step, p.seed, flux.is_some() as u32],
                [p.rain, p.capacity, p.dissolve, p.deposit],
                [p.keep, p.gx, p.gy, 0.0],
            ))
        }
        _ => None,
    };
    if let Some((ints, a, b4)) = erosion {
        let mut b = Vec::with_capacity(EROSION_PARAMS_SIZE as usize);
        for v in [w, h, wrap, ints[0], ints[1], ints[2], 0, 0] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        for v in a.into_iter().chain(b4) {
            b.extend_from_slice(&v.to_le_bytes());
        }
        return b;
    }
    let taps = kernel_weights(pass, w, h, uniforms).map_or(0, |wt| wt.len() as u32 - 1);
    let axis = match pass.kind {
        PassKind::Blur { axis: Axis::Y, .. } => 1,
        _ => 0,
    };
    let threshold = match pass.kind {
        PassKind::EdtColumns { threshold, .. } => threshold.value(uniforms),
        _ => 0.0,
    };
    let mut b = Vec::with_capacity(KERNEL_PARAMS_SIZE as usize);
    for v in [w, h, taps, wrap, axis, 0, 0, 0] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    let (sx, sy) = (1.0 / w as f32, 1.0 / h as f32);
    for v in [sx, sy, edt_shift(w, h), threshold] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    b
}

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
/// only in those share one module and one pipeline (docs/design/backends.md).
pub fn generate(program: &Program) -> String {
    generate_stage(program, Target::Buffer, &[])
}

/// Generate the WGSL module of one stage: `program` writing to `target`,
/// where `passes` are the staged program's passes (for the addressing of the
/// ones it reads). With [`Target::Buffer`] and no pass reads this is exactly
/// [`generate`]. Like it, the module depends only on structure.
///
/// # Panics
/// If `program` reads a pass that `passes` does not have.
pub fn generate_stage(program: &Program, target: Target, passes: &[Pass]) -> String {
    let reads = program.passes_read();
    let binding = |p: PassId| -> (usize, bool) {
        let k = reads.binary_search(&p).expect("a pass the program reads");
        let pass = passes
            .get(p as usize)
            .unwrap_or_else(|| panic!("the program reads pass {p}, which is not given"));
        (k, pass.addr == Addr::Wrap)
    };
    let mut s = String::with_capacity(PRELUDE.len() + program.ops.len() * 48);
    s.push_str(PRELUDE);
    if !reads.is_empty() {
        s.push_str(SAMPLE);
    }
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
    s.push_str("}\n\n@group(0) @binding(0) var<uniform> P: Params;\n");
    match target {
        Target::Buffer => {
            s.push_str("@group(0) @binding(1) var<storage, read_write> out_buf: array<f32>;\n")
        }
        Target::Texture { channels } => {
            let _ = writeln!(
                s,
                "@group(0) @binding(1) var out_tex: texture_storage_2d<{}, write>;",
                format_name(channels)
            );
        }
    }
    for (k, p) in reads.iter().enumerate() {
        let _ = writeln!(
            s,
            "@group(0) @binding({}) var t{k}: texture_2d<f32>; // pass {p}",
            FIRST_TEXTURE as usize + k
        );
    }
    // The stage's entry point, and its pixel-centre coordinates on its grid.
    let (cu, cv) = match target {
        Target::Buffer => {
            s.push_str(
                "
@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= P.width || gid.y >= P.rows) { return; }
    let y = P.y0 + gid.y;
    let plane = P.width * P.rows;
    let idx = gid.y * P.width + gid.x;
",
            );
            (
                "(f32(gid.x) + 0.5) / f32(P.width)",
                "(f32(y) + 0.5) / f32(P.height)",
            )
        }
        Target::Texture { .. } => {
            s.push_str(
                "
@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dims = textureDimensions(out_tex);
    if (gid.x >= dims.x || gid.y >= dims.y) { return; }
",
            );
            (
                "(f32(gid.x) + 0.5) / f32(dims.x)",
                "(f32(gid.y) + 0.5) / f32(dims.y)",
            )
        }
    };
    for (i, op) in program.ops.iter().enumerate() {
        let _ = write!(s, "    let r{i} = ");
        match *op {
            Op::Const(c) => s.push_str(&literal(c)),
            Op::Param(k) => {
                let _ = write!(s, "P.u[{}u][{}u]", k / 4, k % 4);
            }
            Op::CoordU => s.push_str(cu),
            Op::CoordV => s.push_str(cv),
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
                    BinOp::Atan2 => write!(s, "i_atan2(r{a}, r{b})"),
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
            Op::Sample { pass, chan, u, v } => {
                let (k, wrap) = binding(pass);
                let _ = write!(s, "s_sample(t{k}, {chan}u, r{u}, r{v}, {wrap})");
            }
            Op::Load { pass, chan } => {
                let (k, wrap) = binding(pass);
                let _ = write!(s, "s_load(t{k}, {chan}u, {cu}, {cv}, {wrap})");
            }
        }
        s.push_str(";\n");
    }
    match target {
        Target::Buffer => {
            let mut ch = 0;
            for o in &program.outputs {
                let _ = writeln!(s, "    // out {}: {}", o.name, o.ty);
                for r in &o.regs {
                    let _ = writeln!(s, "    out_buf[{ch}u * plane + idx] = r{r};");
                    ch += 1;
                }
            }
        }
        Target::Texture { .. } => {
            // A pass has one output; unused texture channels are zero.
            let texel: Vec<String> = program
                .outputs
                .iter()
                .flat_map(|o| o.regs.iter().map(|r| format!("r{r}")))
                .chain(std::iter::repeat_n("0.0".to_string(), 4))
                .take(4)
                .collect();
            let _ = writeln!(
                s,
                "    textureStore(out_tex, vec2<i32>(gid.xy), vec4<f32>({}));",
                texel.join(", ")
            );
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
