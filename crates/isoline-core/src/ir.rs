//! The scalar SSA IR.
//!
//! A [`Program`] is a flat list of [`Op`]s in topological order. A register is
//! the index of the op that defines it; every op produces exactly one `f32`.
//! There is no control flow. Programs are built through a [`Builder`], which
//! hash-conses (CSE) and constant-folds as it goes; [`Builder::finish`] runs
//! dead-code elimination and renumbers registers densely.
//!
//! [`Op::Param`] loads a *uniform slot*: a value that is not baked into the
//! program's structure, so two programs that differ only in their
//! [`Program::uniforms`] share one GPU pipeline (docs/design/backends.md). The
//! builder never folds a slot.
//!
//! **Stages** (docs/design/passes.md). A graph with passes compiles to a
//! [`Staged`] program: a list of [`Pass`]es in topological order, each
//! evaluated into a [`Texture`](crate::Texture) on its own grid, then the
//! `main` program that produces the outputs. Later stages read earlier passes
//! with [`Op::Sample`] (bilinear) and [`Op::Load`] (exact texel). One
//! [`Builder`] builds every stage, so CSE and uniform slots are shared; a
//! pass is registered with [`Builder::eval_pass`] and the whole DAG comes out
//! of [`Builder::finish_staged`]. A graph without passes is one stage whose
//! `main` is exactly the [`Program`] that [`Builder::finish`] returns.

use std::collections::HashMap;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use crate::erosion::{HydraulicStage, ThermalStage};
use crate::kernel::{Axis, BlurKind};
use crate::sample::{Addr, ImageData, Texture};
use crate::types::Type;
use crate::{noise, scalar};

/// A register: the index of the op that defines it.
pub type Reg = u32;

/// A pass: its index in [`Staged::passes`] (or, while building, in the
/// [`Builder`]'s pass list).
pub type PassId = u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum UnOp {
    Neg,
    Abs,
    Floor,
    Ceil,
    Fract,
    Round,
    Trunc,
    Sqrt,
    Sin,
    Cos,
    Tan,
    Exp,
    Log,
    Sign,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Min,
    Max,
    Pow,
    Atan2,
    Mod,
    /// `step(edge, x)`: `1` if `x >= edge` else `0`.
    Step,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TernOp {
    /// `clamp(x, lo, hi) = min(max(x, lo), hi)`
    Clamp,
    /// `mix(a, b, t) = a + (b - a) * t`
    Mix,
    /// `smoothstep(e0, e1, x)` written out as a polynomial.
    Smoothstep,
    /// `select(c, a, b) = c > 0 ? a : b`
    Select,
}

/// Primitive kernels that cannot be expressed in IR. They are implemented
/// twice: in Rust ([`crate::noise`]) and in WGSL (the GPU prelude).
///
/// Lattice-noise arguments are `(x, y, period_x, period_y, seed)` where `x, y`
/// are already in lattice units and a period `<= 0` disables wrapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Intrinsic {
    /// `(x, y, seed)` → `[0, 1)` hash of the integer cell `floor(x), floor(y)`.
    Hash,
    /// Value noise, `[0, 1)`.
    Value,
    /// Gradient (Perlin) noise, `[0, 1]`.
    Perlin,
    /// Simplex noise on a sheared triangular lattice, approx. `[0, 1]`.
    Simplex,
    /// `(x, y, px, py, seed, jitter)` → distance to the nearest feature point.
    WorleyF1,
    /// `(x, y, px, py, seed, jitter)` → distance to the second-nearest point.
    WorleyF2,
}

impl Intrinsic {
    pub fn arity(self) -> usize {
        match self {
            Intrinsic::Hash => 3,
            Intrinsic::Value | Intrinsic::Perlin | Intrinsic::Simplex => 5,
            Intrinsic::WorleyF1 | Intrinsic::WorleyF2 => 6,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Intrinsic::Hash => "hash",
            Intrinsic::Value => "value",
            Intrinsic::Perlin => "perlin",
            Intrinsic::Simplex => "simplex",
            Intrinsic::WorleyF1 => "worley_f1",
            Intrinsic::WorleyF2 => "worley_f2",
        }
    }

    /// Reference implementation (shared by the constant folder and the CPU backend).
    #[inline(always)]
    pub fn eval(self, a: &[f32]) -> f32 {
        match self {
            Intrinsic::Hash => noise::hash01(a[0], a[1], a[2]),
            Intrinsic::Value => noise::value(a[0], a[1], a[2], a[3], a[4]),
            Intrinsic::Perlin => noise::perlin(a[0], a[1], a[2], a[3], a[4]),
            Intrinsic::Simplex => noise::simplex(a[0], a[1], a[2], a[3], a[4]),
            Intrinsic::WorleyF1 => noise::worley(a[0], a[1], a[2], a[3], a[4], a[5]).0,
            Intrinsic::WorleyF2 => noise::worley(a[0], a[1], a[2], a[3], a[4], a[5]).1,
        }
    }
}

pub const MAX_INTRINSIC_ARGS: usize = 6;

#[derive(Clone, Copy, Debug)]
pub enum Op {
    Const(f32),
    /// Uniform slot `i`: its value is [`Program::uniforms`]`[i]`.
    Param(u32),
    CoordU,
    CoordV,
    Un(UnOp, Reg),
    Bin(BinOp, Reg, Reg),
    Tern(TernOp, Reg, Reg, Reg),
    /// Unused trailing argument slots are `0` and ignored.
    Intr(Intrinsic, [Reg; MAX_INTRINSIC_ARGS]),
    /// Bilinear sample of channel `chan` of `pass` at `(u, v)`, with the
    /// pass's addressing ([`Texture::sample`]).
    Sample {
        pass: PassId,
        chan: u8,
        u: Reg,
        v: Reg,
    },
    /// Exact read of channel `chan` of `pass`: the texel that contains the
    /// current coordinate ([`Texture::load`]). Lowering emits it for aligned
    /// reads only (docs/design/passes.md): the coordinate is the stage's own `uv` and the
    /// pass's grid is the stage's grid, so it reads texel `(x, y)` at pixel
    /// `(x, y)`.
    Load {
        pass: PassId,
        chan: u8,
    },
}

impl Op {
    /// Calls `f` for every operand register of this op.
    pub fn for_each_operand(&self, mut f: impl FnMut(Reg)) {
        match *self {
            Op::Const(_) | Op::Param(_) | Op::CoordU | Op::CoordV => {}
            Op::Un(_, a) => f(a),
            Op::Bin(_, a, b) => {
                f(a);
                f(b);
            }
            Op::Tern(_, a, b, c) => {
                f(a);
                f(b);
                f(c);
            }
            Op::Intr(i, args) => args[..i.arity()].iter().for_each(|&r| f(r)),
            Op::Sample { u, v, .. } => {
                f(u);
                f(v);
            }
            Op::Load { .. } => {}
        }
    }

    /// The pass this op reads, if it reads one.
    pub fn pass(&self) -> Option<PassId> {
        match *self {
            Op::Sample { pass, .. } | Op::Load { pass, .. } => Some(pass),
            _ => None,
        }
    }

    fn map_operands(&self, f: impl Fn(Reg) -> Reg) -> Op {
        match *self {
            Op::Const(_) | Op::Param(_) | Op::CoordU | Op::CoordV => *self,
            Op::Un(o, a) => Op::Un(o, f(a)),
            Op::Bin(o, a, b) => Op::Bin(o, f(a), f(b)),
            Op::Tern(o, a, b, c) => Op::Tern(o, f(a), f(b), f(c)),
            Op::Intr(i, mut args) => {
                for r in &mut args[..i.arity()] {
                    *r = f(*r);
                }
                Op::Intr(i, args)
            }
            Op::Sample { pass, chan, u, v } => Op::Sample {
                pass,
                chan,
                u: f(u),
                v: f(v),
            },
            Op::Load { .. } => *self,
        }
    }
}

// Constants compare by bit pattern so that `0.0` and `-0.0` stay distinct.
impl PartialEq for Op {
    fn eq(&self, other: &Op) -> bool {
        match (self, other) {
            (Op::Const(a), Op::Const(b)) => a.to_bits() == b.to_bits(),
            (Op::Param(a), Op::Param(b)) => a == b,
            (Op::CoordU, Op::CoordU) | (Op::CoordV, Op::CoordV) => true,
            (Op::Un(o1, a1), Op::Un(o2, a2)) => o1 == o2 && a1 == a2,
            (Op::Bin(o1, a1, b1), Op::Bin(o2, a2, b2)) => o1 == o2 && a1 == a2 && b1 == b2,
            (Op::Tern(o1, a1, b1, c1), Op::Tern(o2, a2, b2, c2)) => {
                o1 == o2 && a1 == a2 && b1 == b2 && c1 == c2
            }
            (Op::Intr(i1, a1), Op::Intr(i2, a2)) => i1 == i2 && a1 == a2,
            (
                Op::Sample {
                    pass: p1,
                    chan: c1,
                    u: u1,
                    v: v1,
                },
                Op::Sample {
                    pass: p2,
                    chan: c2,
                    u: u2,
                    v: v2,
                },
            ) => p1 == p2 && c1 == c2 && u1 == u2 && v1 == v2,
            (Op::Load { pass: p1, chan: c1 }, Op::Load { pass: p2, chan: c2 }) => {
                p1 == p2 && c1 == c2
            }
            _ => false,
        }
    }
}

impl Eq for Op {}

impl Hash for Op {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self).hash(state);
        match self {
            Op::Const(c) => c.to_bits().hash(state),
            Op::Param(i) => i.hash(state),
            Op::CoordU | Op::CoordV => {}
            Op::Un(o, a) => (o, a).hash(state),
            Op::Bin(o, a, b) => (o, a, b).hash(state),
            Op::Tern(o, a, b, c) => (o, a, b, c).hash(state),
            Op::Intr(i, a) => (i, a).hash(state),
            Op::Sample { pass, chan, u, v } => (pass, chan, u, v).hash(state),
            Op::Load { pass, chan } => (pass, chan).hash(state),
        }
    }
}

/// A named output: one register per component of `ty`.
#[derive(Clone, Debug, PartialEq)]
pub struct Output {
    pub name: String,
    pub ty: Type,
    pub regs: Vec<Reg>,
}

/// An optimised, dead-code-free program.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Program {
    pub ops: Vec<Op>,
    pub outputs: Vec<Output>,
    /// The value of each uniform slot ([`Op::Param`]). Empty when every
    /// param is folded into the ops.
    pub uniforms: Vec<f32>,
}

impl Program {
    /// Total number of output channels (sum of components over all outputs).
    pub fn channel_count(&self) -> usize {
        self.outputs.iter().map(|o| o.regs.len()).sum()
    }

    /// Restrict the program to the named outputs (in the given order) and re-run DCE.
    pub fn select_outputs(&self, names: &[&str]) -> Program {
        let outputs: Vec<Output> = names
            .iter()
            .filter_map(|n| self.outputs.iter().find(|o| o.name == *n).cloned())
            .collect();
        dce(&self.ops, outputs, self.uniforms.clone())
    }

    /// Do `self` and `other` have the same structure: the same ops and
    /// outputs, whatever their uniform values? Such programs share one GPU
    /// pipeline.
    pub fn same_structure(&self, other: &Program) -> bool {
        self.ops == other.ops
            && self.outputs == other.outputs
            && self.uniforms.len() == other.uniforms.len()
    }

    /// Evaluate every output at a single coordinate (slow; for tests and tooling).
    ///
    /// # Panics
    /// If the program reads a pass; use [`Self::eval_at_with`].
    pub fn eval_at(&self, u: f32, v: f32) -> Vec<Vec<f32>> {
        self.eval_at_with(u, v, &[])
    }

    /// [`Self::eval_at`] for a program that reads passes: `passes[p]` is the
    /// texture of pass `p`.
    ///
    /// # Panics
    /// If the program reads a pass that `passes` does not hold.
    pub fn eval_at_with(&self, u: f32, v: f32, passes: &[Option<&Texture>]) -> Vec<Vec<f32>> {
        let mut regs = vec![0f32; self.ops.len()];
        for (i, op) in self.ops.iter().enumerate() {
            regs[i] = eval_op(op, &regs, &self.uniforms, u, v, passes);
        }
        self.outputs
            .iter()
            .map(|o| o.regs.iter().map(|&r| regs[r as usize]).collect())
            .collect()
    }

    /// The passes this program reads, ascending and without duplicates.
    pub fn passes_read(&self) -> Vec<PassId> {
        let mut p: Vec<PassId> = self.ops.iter().filter_map(Op::pass).collect();
        p.sort_unstable();
        p.dedup();
        p
    }

    /// Renumber the passes this program reads.
    fn map_passes(&mut self, f: impl Fn(PassId) -> PassId) {
        for op in &mut self.ops {
            match op {
                Op::Sample { pass, .. } | Op::Load { pass, .. } => *pass = f(*pass),
                _ => {}
            }
        }
    }
}

/// The texture of pass `p`, or a panic naming it.
#[inline(always)]
pub fn pass_texture<'a>(passes: &[Option<&'a Texture>], p: PassId) -> &'a Texture {
    match passes.get(p as usize) {
        Some(Some(t)) => t,
        _ => panic!("pass {p} is read but its texture is not available"),
    }
}

#[inline]
fn eval_op(
    op: &Op,
    regs: &[f32],
    uniforms: &[f32],
    u: f32,
    v: f32,
    passes: &[Option<&Texture>],
) -> f32 {
    let r = |x: Reg| regs[x as usize];
    match *op {
        Op::Const(c) => c,
        Op::Param(i) => uniforms[i as usize],
        Op::CoordU => u,
        Op::CoordV => v,
        Op::Un(o, a) => scalar::un(o, r(a)),
        Op::Bin(o, a, b) => scalar::bin(o, r(a), r(b)),
        Op::Tern(o, a, b, c) => scalar::tern(o, r(a), r(b), r(c)),
        Op::Intr(i, args) => {
            let mut v = [0f32; MAX_INTRINSIC_ARGS];
            for k in 0..i.arity() {
                v[k] = r(args[k]);
            }
            i.eval(&v)
        }
        Op::Sample {
            pass,
            chan,
            u: su,
            v: sv,
        } => pass_texture(passes, pass).sample(chan as usize, r(su), r(sv)),
        Op::Load { pass, chan } => pass_texture(passes, pass).load(chan as usize, u, v),
    }
}

/// Builds a [`Program`], hash-consing and constant-folding every op.
#[derive(Default)]
pub struct Builder {
    ops: Vec<Op>,
    memo: HashMap<Op, Reg>,
    uniforms: Vec<f32>,
    passes: Vec<PassDef>,
    pass_memo: HashMap<PassKey, PassId>,
}

/// A pass registered with a [`Builder`], before dead-code elimination.
struct PassDef {
    name: String,
    ty: Type,
    key: PassKey,
    /// The decoded image of an image pass.
    image: Option<Arc<ImageData>>,
}

/// What identifies a pass (docs/design/passes.md): the IR of its input, its
/// kind, resolution and addressing. Its name does not count.
#[derive(Clone, PartialEq, Eq, Hash)]
struct PassKey {
    kind: DefKind,
    res: Res,
    addr: Addr,
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum DefKind {
    /// Evaluate these registers at the pass's texel centres.
    Eval(Vec<Reg>),
    /// An image input, by its content hash (its size is the pass's `res`).
    Image(u64),
    /// An operator kernel over an earlier pass.
    Kernel(Kernel),
}

/// An operator kernel (docs/design/passes.md) as the [`Builder`] takes it: its scalar
/// arguments are registers that must be constants or uniform slots
/// ([`Builder::param`]), which become a [`Scalar`] in the [`PassKind`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kernel {
    /// One direction of a separable blur ([`PassKind::Blur`]).
    Blur {
        src: PassId,
        axis: Axis,
        kind: BlurKind,
        radius: Reg,
    },
    /// The distance transform's column stage ([`PassKind::EdtColumns`]).
    EdtColumns { src: PassId, threshold: Reg },
    /// The distance transform's row stage ([`PassKind::EdtRows`]).
    EdtRows { src: PassId },
    /// One pass of a thermal erosion step ([`PassKind::Thermal`]):
    /// `[talus, rate, scale]`.
    Thermal {
        src: PassId,
        stage: ThermalStage,
        args: [Reg; 3],
    },
    /// One pass of a hydraulic erosion step ([`PassKind::Hydraulic`]):
    /// `[rain, capacity, dissolve, deposit, evaporate, scale, seed]`.
    Hydraulic {
        stage: HydraulicStage,
        state: PassId,
        flux: Option<PassId>,
        step: u32,
        args: [Reg; 7],
    },
}

impl Kernel {
    /// The pass the kernel reads first, whose grid it runs on.
    pub fn src(self) -> PassId {
        match self {
            Kernel::Blur { src, .. }
            | Kernel::EdtColumns { src, .. }
            | Kernel::EdtRows { src }
            | Kernel::Thermal { src, .. } => src,
            Kernel::Hydraulic { state, .. } => state,
        }
    }

    /// Every pass the kernel reads.
    pub fn srcs(self) -> Vec<PassId> {
        match self {
            Kernel::Hydraulic { state, flux, .. } => std::iter::once(state).chain(flux).collect(),
            k => vec![k.src()],
        }
    }

    /// The kernel's scalar arguments.
    fn scalars(&self) -> Vec<Reg> {
        match *self {
            Kernel::Blur { radius, .. } => vec![radius],
            Kernel::EdtColumns { threshold, .. } => vec![threshold],
            Kernel::EdtRows { .. } => vec![],
            Kernel::Thermal { args, .. } => args.to_vec(),
            Kernel::Hydraulic { args, .. } => args.to_vec(),
        }
    }

    fn pass_kind(self, ops: &[Op], remap: &[PassId]) -> PassKind {
        let scalar = |r: Reg| match ops[r as usize] {
            Op::Const(c) => Scalar::Const(c),
            Op::Param(k) => Scalar::Slot(k),
            op => panic!("a kernel argument must be a constant or a uniform slot, not {op:?}"),
        };
        let src = remap[self.src() as usize];
        match self {
            Kernel::Blur {
                axis, kind, radius, ..
            } => PassKind::Blur {
                src,
                axis,
                kind,
                radius: scalar(radius),
            },
            Kernel::EdtColumns { threshold, .. } => PassKind::EdtColumns {
                src,
                threshold: scalar(threshold),
            },
            Kernel::EdtRows { .. } => PassKind::EdtRows { src },
            Kernel::Thermal { stage, args, .. } => PassKind::Thermal {
                src,
                stage,
                args: ThermalArgs {
                    talus: scalar(args[0]),
                    rate: scalar(args[1]),
                    scale: scalar(args[2]),
                },
            },
            Kernel::Hydraulic {
                stage,
                flux,
                step,
                args,
                ..
            } => PassKind::Hydraulic {
                stage,
                state: src,
                flux: flux.map(|f| remap[f as usize]),
                step,
                args: HydraulicArgs {
                    rain: scalar(args[0]),
                    capacity: scalar(args[1]),
                    dissolve: scalar(args[2]),
                    deposit: scalar(args[3]),
                    evaporate: scalar(args[4]),
                    scale: scalar(args[5]),
                    seed: scalar(args[6]),
                },
            },
        }
    }
}

impl Builder {
    pub fn new() -> Builder {
        Builder::default()
    }

    pub fn len(&self) -> usize {
        self.ops.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    pub fn op(&self, r: Reg) -> Op {
        self.ops[r as usize]
    }

    /// The constant value of `r`, if it is a constant.
    pub fn const_value(&self, r: Reg) -> Option<f32> {
        match self.ops[r as usize] {
            Op::Const(c) => Some(c),
            _ => None,
        }
    }

    fn intern(&mut self, op: Op) -> Reg {
        if let Some(&r) = self.memo.get(&op) {
            return r;
        }
        let r = self.ops.len() as Reg;
        self.ops.push(op);
        self.memo.insert(op, r);
        r
    }

    pub fn constant(&mut self, c: f32) -> Reg {
        self.intern(Op::Const(c))
    }

    /// How many uniform slots the program has so far.
    pub fn uniform_count(&self) -> usize {
        self.uniforms.len()
    }

    /// A new uniform slot holding `value`, loaded as an opaque register
    /// (never folded). Callers dedupe slots themselves; every call adds one.
    pub fn param(&mut self, value: f32) -> Reg {
        let slot = self.uniforms.len() as u32;
        self.uniforms.push(value);
        self.intern(Op::Param(slot))
    }

    pub fn coord_u(&mut self) -> Reg {
        self.intern(Op::CoordU)
    }

    pub fn coord_v(&mut self) -> Reg {
        self.intern(Op::CoordV)
    }

    /// Register a pointwise pass (docs/design/passes.md, `PassKind::Eval`): `regs` (one per
    /// component of `ty`, 1–4) evaluated at the texel centres of its grid,
    /// where `uv` is the pass's own pixel centre. Identical passes (same
    /// registers, resolution and addressing) are one pass; the first name
    /// wins. Its registers can only read passes registered before it, so
    /// passes are in topological order by construction.
    ///
    /// # Panics
    /// If `regs` does not have one register per component of `ty`.
    pub fn eval_pass(
        &mut self,
        name: &str,
        ty: Type,
        regs: Vec<Reg>,
        res: Res,
        addr: Addr,
    ) -> PassId {
        assert_eq!(
            regs.len(),
            ty.components(),
            "pass `{name}`: wrong register count"
        );
        let key = PassKey {
            kind: DefKind::Eval(regs),
            res,
            addr,
        };
        if let Some(&p) = self.pass_memo.get(&key) {
            return p;
        }
        let p = self.passes.len() as PassId;
        self.passes.push(PassDef {
            name: name.to_string(),
            ty,
            key: key.clone(),
            image: None,
        });
        self.pass_memo.insert(key, p);
        p
    }

    /// Register an image input as a pass (docs/design/compiler.md): its texels
    /// are the decoded image (RGBA, so four channels) on a
    /// `width × height` grid, read with `addr`. The same image with the same
    /// addressing is one pass.
    pub fn image_pass(&mut self, image: &Arc<ImageData>, addr: Addr) -> PassId {
        let key = PassKey {
            kind: DefKind::Image(image.hash),
            res: Res::Size(image.width, image.height),
            addr,
        };
        if let Some(&p) = self.pass_memo.get(&key) {
            return p;
        }
        let p = self.passes.len() as PassId;
        self.passes.push(PassDef {
            name: image.name.clone(),
            ty: Type::Color,
            key: key.clone(),
            image: Some(image.clone()),
        });
        self.pass_memo.insert(key, p);
        p
    }

    /// Register an operator kernel (docs/design/passes.md) as a pass of type `ty` reading
    /// `kernel.src()`, on that pass's grid and addressing. Identical kernels
    /// over the same pass with the same arguments are one pass.
    ///
    /// # Panics
    /// If a scalar argument is neither a constant nor a uniform slot.
    pub fn kernel_pass(&mut self, name: &str, ty: Type, kernel: Kernel) -> PassId {
        let src = &self.passes[kernel.src() as usize].key;
        let (res, addr) = (src.res, src.addr);
        for r in kernel.scalars() {
            assert!(
                matches!(self.ops[r as usize], Op::Const(_) | Op::Param(_)),
                "pass `{name}`: a kernel argument must be a constant or a uniform slot"
            );
        }
        for q in kernel.srcs() {
            let k = &self.passes[q as usize].key;
            assert!(
                (k.res, k.addr) == (res, addr),
                "pass `{name}`: a kernel reads passes on one grid"
            );
        }
        let key = PassKey {
            kind: DefKind::Kernel(kernel),
            res,
            addr,
        };
        if let Some(&p) = self.pass_memo.get(&key) {
            return p;
        }
        let p = self.passes.len() as PassId;
        self.passes.push(PassDef {
            name: name.to_string(),
            ty,
            key: key.clone(),
            image: None,
        });
        self.pass_memo.insert(key, p);
        p
    }

    /// The addressing of pass `p`.
    pub fn pass_addr(&self, p: PassId) -> Addr {
        self.passes[p as usize].key.addr
    }

    /// The number of channels of pass `p`.
    pub fn pass_channels(&self, p: PassId) -> usize {
        self.passes[p as usize].ty.components()
    }

    /// Is pass `p` an image input (rather than a computed pass)?
    pub fn is_image_pass(&self, p: PassId) -> bool {
        self.passes[p as usize].image.is_some()
    }

    /// The resolution of pass `p`.
    pub fn pass_res(&self, p: PassId) -> Res {
        self.passes[p as usize].key.res
    }

    /// Bilinear sample of channel `chan` of pass `p` at `(u, v)`.
    pub fn sample(&mut self, p: PassId, chan: u8, u: Reg, v: Reg) -> Reg {
        self.check_chan(p, chan);
        self.intern(Op::Sample {
            pass: p,
            chan,
            u,
            v,
        })
    }

    /// Exact texel read of channel `chan` of pass `p` at the current pixel.
    /// Only correct for aligned reads; prefer [`Self::read`].
    pub fn load(&mut self, p: PassId, chan: u8) -> Reg {
        self.check_chan(p, chan);
        self.intern(Op::Load { pass: p, chan })
    }

    /// Read channel `chan` of pass `p` at `(u, v)` from a stage whose grid
    /// is `reader`: a [`Self::load`] when the read is aligned (the
    /// coordinate is the stage's own `uv` and the grids are equal, docs/design/passes.md),
    /// else a [`Self::sample`].
    pub fn read(&mut self, p: PassId, chan: u8, u: Reg, v: Reg, reader: Res) -> Reg {
        let aligned = self.ops[u as usize] == Op::CoordU
            && self.ops[v as usize] == Op::CoordV
            && self.pass_res(p) == reader;
        if aligned {
            self.load(p, chan)
        } else {
            self.sample(p, chan, u, v)
        }
    }

    fn check_chan(&self, p: PassId, chan: u8) {
        let def = &self.passes[p as usize];
        assert!(
            (chan as usize) < def.ty.components(),
            "pass `{}` has no channel {chan}",
            def.name
        );
    }

    pub fn un(&mut self, op: UnOp, a: Reg) -> Reg {
        if let Some(x) = self.const_value(a) {
            return self.constant(scalar::un(op, x));
        }
        // Exact identities.
        if let Op::Un(inner, x) = self.ops[a as usize] {
            match (op, inner) {
                (UnOp::Neg, UnOp::Neg) => return x,
                (UnOp::Abs | UnOp::Floor | UnOp::Ceil | UnOp::Round | UnOp::Trunc, i)
                    if i == op =>
                {
                    return a;
                }
                _ => {}
            }
        }
        self.intern(Op::Un(op, a))
    }

    pub fn bin(&mut self, op: BinOp, a: Reg, b: Reg) -> Reg {
        let ca = self.const_value(a);
        let cb = self.const_value(b);
        if let (Some(x), Some(y)) = (ca, cb) {
            return self.constant(scalar::bin(op, x, y));
        }
        let is = |c: Option<f32>, v: f32| c.is_some_and(|c| c.to_bits() == v.to_bits());
        match op {
            // x + -0.0 == x exactly (x + 0.0 is not: -0.0 + 0.0 == +0.0).
            BinOp::Add if is(cb, -0.0) => return a,
            BinOp::Add if is(ca, -0.0) => return b,
            BinOp::Sub if is(cb, 0.0) => return a,
            BinOp::Mul if is(cb, 1.0) => return a,
            BinOp::Mul if is(ca, 1.0) => return b,
            BinOp::Div if is(cb, 1.0) => return a,
            BinOp::Pow if is(cb, 1.0) => return a,
            BinOp::Min | BinOp::Max if a == b => return a,
            _ => {}
        }
        // Canonical operand order for commutative ops so `a+b` and `b+a` share a register.
        let (a, b) = match op {
            BinOp::Add | BinOp::Mul if a > b => (b, a),
            _ => (a, b),
        };
        self.intern(Op::Bin(op, a, b))
    }

    pub fn tern(&mut self, op: TernOp, a: Reg, b: Reg, c: Reg) -> Reg {
        if let (Some(x), Some(y), Some(z)) = (
            self.const_value(a),
            self.const_value(b),
            self.const_value(c),
        ) {
            return self.constant(scalar::tern(op, x, y, z));
        }
        match op {
            TernOp::Select => {
                if let Some(cond) = self.const_value(a) {
                    return if cond > 0.0 { b } else { c };
                }
                if b == c {
                    return b;
                }
            }
            TernOp::Mix if a == b => return a,
            _ => {}
        }
        self.intern(Op::Tern(op, a, b, c))
    }

    pub fn intr(&mut self, i: Intrinsic, args: &[Reg]) -> Reg {
        assert_eq!(
            args.len(),
            i.arity(),
            "wrong arity for intrinsic {}",
            i.name()
        );
        let mut a = [0 as Reg; MAX_INTRINSIC_ARGS];
        a[..args.len()].copy_from_slice(args);
        if args.iter().all(|&r| self.const_value(r).is_some()) {
            let mut v = [0f32; MAX_INTRINSIC_ARGS];
            for (k, &r) in args.iter().enumerate() {
                v[k] = self.const_value(r).unwrap();
            }
            return self.constant(i.eval(&v));
        }
        self.intern(Op::Intr(i, a))
    }

    /// Finish building: keep only ops reachable from `outputs` and renumber densely.
    ///
    /// # Panics
    /// If the outputs read a pass; use [`Self::finish_staged`].
    pub fn finish(self, outputs: Vec<Output>) -> Program {
        let p = dce(&self.ops, outputs, self.uniforms);
        assert!(
            p.ops.iter().all(|op| op.pass().is_none()),
            "the program reads passes; use finish_staged"
        );
        p
    }

    /// Finish building a staged program whose final stage produces
    /// `outputs`. Dead-code elimination runs over each stage and over the
    /// stage DAG: only passes that the outputs reach are kept, renumbered
    /// densely in order. Every stage's program carries the builder's full
    /// uniform slots, so all stages share one uniform block. Without passes
    /// this is `Staged::from(self.finish(outputs))`.
    pub fn finish_staged(self, outputs: Vec<Output>) -> Staged {
        let mut main = dce(&self.ops, outputs, self.uniforms.clone());
        let n = self.passes.len();
        let mut live = vec![false; n];
        for p in main.passes_read() {
            live[p as usize] = true;
        }
        let mut programs: Vec<Option<Program>> = vec![None; n];
        // A pass reads only earlier passes, so one backward sweep finds them all.
        for p in (0..n).rev() {
            if !live[p] {
                continue;
            }
            let def = &self.passes[p];
            let regs = match &def.key.kind {
                DefKind::Eval(regs) => regs,
                DefKind::Kernel(k) => {
                    for q in k.srcs() {
                        live[q as usize] = true;
                    }
                    continue;
                }
                DefKind::Image(_) => continue,
            };
            let prog = dce(
                &self.ops,
                vec![Output {
                    name: def.name.clone(),
                    ty: def.ty,
                    regs: regs.clone(),
                }],
                self.uniforms.clone(),
            );
            for q in prog.passes_read() {
                debug_assert!((q as usize) < p, "pass {p} reads a later pass {q}");
                live[q as usize] = true;
            }
            programs[p] = Some(prog);
        }
        let mut remap = vec![PassId::MAX; n];
        let mut passes = Vec::new();
        for (p, prog) in programs.into_iter().enumerate() {
            if !live[p] {
                continue;
            }
            let def = &self.passes[p];
            let kind = match (&def.key.kind, prog, &def.image) {
                (DefKind::Eval(_), Some(mut prog), _) => {
                    prog.map_passes(|q| remap[q as usize]);
                    PassKind::Eval(prog)
                }
                (DefKind::Image(_), _, Some(image)) => PassKind::Image(image.clone()),
                (DefKind::Kernel(k), _, _) => k.pass_kind(&self.ops, &remap),
                _ => unreachable!("pass {p} has no definition"),
            };
            remap[p] = passes.len() as PassId;
            passes.push(Pass {
                name: def.name.clone(),
                res: def.key.res,
                addr: def.key.addr,
                channels: def.ty.components() as u8,
                kind,
            });
        }
        main.map_passes(|q| remap[q as usize]);
        Staged { passes, main }
    }
}

/// The grid of a pass (docs/design/passes.md, `res`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Res {
    /// A square `R×R` grid.
    Fixed(u32),
    /// A `W×H` grid: an image input's own size.
    Size(u32, u32),
    /// The bake size, resolved when baking.
    Auto,
}

impl Res {
    /// The grid size at a bake of `width × height`.
    pub fn size(self, width: u32, height: u32) -> (u32, u32) {
        match self {
            Res::Fixed(r) => (r, r),
            Res::Size(w, h) => (w, h),
            Res::Auto => (width, height),
        }
    }

    /// The texel size in uv, with `bake` the bake's texel (for `auto`).
    pub fn texel(self, bake: (f32, f32)) -> (f32, f32) {
        match self {
            Res::Fixed(r) => (1.0 / r as f32, 1.0 / r as f32),
            Res::Size(w, h) => (1.0 / w as f32, 1.0 / h as f32),
            Res::Auto => bake,
        }
    }
}

impl fmt::Display for Res {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Res::Fixed(r) => write!(f, "{r}²"),
            Res::Size(w, h) => write!(f, "{w}×{h}"),
            Res::Auto => f.write_str("auto"),
        }
    }
}

/// One materialised field (docs/design/passes.md): evaluated once on its own grid, stored as
/// `channels` planes of `f32`, and read by later stages.
#[derive(Clone, Debug, PartialEq)]
pub struct Pass {
    /// The `pass` item's name, or the builtin that made it (for `isoline ir`
    /// and messages).
    pub name: String,
    pub res: Res,
    pub addr: Addr,
    /// 1–4.
    pub channels: u8,
    pub kind: PassKind,
}

/// A scalar argument of an operator kernel: a constant, or a uniform slot
/// (docs/design/passes.md), so a change to it reruns the kernel without
/// recompiling anything.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Scalar {
    Const(f32),
    /// Uniform slot `k` ([`Op::Param`]).
    Slot(u32),
}

impl Scalar {
    /// The value, given the stages' uniform slots.
    ///
    /// # Panics
    /// If a slot is out of range ([`Staged::validate`] checks it).
    pub fn value(self, uniforms: &[f32]) -> f32 {
        match self {
            Scalar::Const(c) => c,
            Scalar::Slot(k) => uniforms[k as usize],
        }
    }
}

impl fmt::Display for Scalar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Scalar::Const(c) => f.write_str(&fmt_f32(*c)),
            Scalar::Slot(k) => write!(f, "u{k}"),
        }
    }
}

/// The scalar arguments of a thermal erosion pass (`erode_thermal`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ThermalArgs {
    pub talus: Scalar,
    pub rate: Scalar,
    pub scale: Scalar,
}

/// The scalar arguments of a hydraulic erosion pass (`erode_hydraulic` and
/// its siblings). `seed` is always a constant (it is structural).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HydraulicArgs {
    pub rain: Scalar,
    pub capacity: Scalar,
    pub dissolve: Scalar,
    pub deposit: Scalar,
    pub evaporate: Scalar,
    pub scale: Scalar,
    pub seed: Scalar,
}

impl ThermalArgs {
    fn scalars(&self) -> [Scalar; 3] {
        [self.talus, self.rate, self.scale]
    }

    /// The kernel's constants on a `w × h` grid.
    pub fn constants(&self, uniforms: &[f32], w: u32, h: u32) -> crate::erosion::Thermal {
        let v = |s: Scalar| s.value(uniforms);
        crate::erosion::Thermal::new(v(self.talus), v(self.rate), v(self.scale), w, h)
    }
}

impl HydraulicArgs {
    fn scalars(&self) -> [Scalar; 7] {
        [
            self.rain,
            self.capacity,
            self.dissolve,
            self.deposit,
            self.evaporate,
            self.scale,
            self.seed,
        ]
    }

    /// The kernel's constants on a `w × h` grid.
    pub fn constants(&self, uniforms: &[f32], w: u32, h: u32) -> crate::erosion::Hydraulic {
        let v = |s: Scalar| s.value(uniforms);
        crate::erosion::Hydraulic::new(
            v(self.rain),
            v(self.capacity),
            v(self.dissolve),
            v(self.deposit),
            v(self.evaporate),
            v(self.scale),
            v(self.seed),
            w,
            h,
        )
    }
}

/// How a pass computes its texels.
#[derive(Clone, Debug, PartialEq)]
pub enum PassKind {
    /// Pointwise: the program is evaluated at every texel centre of the
    /// pass's grid (with `uv` bound to that centre), and its single output
    /// has `channels` components.
    Eval(Program),
    /// An image input (docs/design/compiler.md): the texels are the decoded
    /// image, used as they are; `res` is its size and `channels` is 4.
    Image(Arc<ImageData>),
    /// One direction of a separable blur of pass `src` (same grid,
    /// addressing and channels): taps from `−m` to `m` along `axis` with the
    /// weights of [`crate::kernel::blur_weights`] for
    /// [`crate::kernel::blur_px`]`(radius, n)`.
    Blur {
        src: PassId,
        axis: Axis,
        kind: BlurKind,
        radius: Scalar,
    },
    /// The distance transform's first stage over the one-channel mask `src`
    /// (same grid and addressing): per texel, the distance in texels to the
    /// nearest texel of the other class in its column, negative inside
    /// ([`crate::kernel::edt_line`]).
    EdtColumns { src: PassId, threshold: Scalar },
    /// The distance transform's second stage over an `EdtColumns` pass:
    /// the signed distance in uv, negative inside ([`crate::kernel`]).
    EdtRows { src: PassId },
    /// One pass of a thermal erosion step over `src` (same grid and
    /// addressing, [`crate::erosion`]): `Outflow` reads the height (one
    /// channel) and writes `(h, k)`; `Apply` reads that and writes the new
    /// height.
    Thermal {
        src: PassId,
        stage: ThermalStage,
        args: ThermalArgs,
    },
    /// One pass of hydraulic erosion step `step` ([`crate::erosion`]), all
    /// four channels: `Flux` reads the state `(b, d, s, a)` and the previous
    /// flux (none before the first step) and writes the new flux; `Erode`
    /// reads the state and the new flux and writes the eroded state;
    /// `Advect` reads the eroded state and the flux and writes the next
    /// state.
    Hydraulic {
        stage: HydraulicStage,
        state: PassId,
        flux: Option<PassId>,
        step: u32,
        args: HydraulicArgs,
    },
}

impl Pass {
    /// The passes this pass reads.
    pub fn passes_read(&self) -> Vec<PassId> {
        match &self.kind {
            PassKind::Eval(p) => p.passes_read(),
            PassKind::Image(_) => Vec::new(),
            PassKind::Blur { src, .. }
            | PassKind::EdtColumns { src, .. }
            | PassKind::EdtRows { src }
            | PassKind::Thermal { src, .. } => vec![*src],
            PassKind::Hydraulic { state, flux, .. } => {
                std::iter::once(*state).chain(*flux).collect()
            }
        }
    }

    /// The program of a pointwise pass (`None` for an image input or a
    /// kernel).
    pub fn program(&self) -> Option<&Program> {
        match &self.kind {
            PassKind::Eval(p) => Some(p),
            _ => None,
        }
    }

    fn program_mut(&mut self) -> Option<&mut Program> {
        match &mut self.kind {
            PassKind::Eval(p) => Some(p),
            _ => None,
        }
    }

    /// Renumber the passes this pass reads.
    fn map_reads(&mut self, f: impl Fn(PassId) -> PassId) {
        match &mut self.kind {
            PassKind::Eval(p) => p.map_passes(f),
            PassKind::Image(_) => {}
            PassKind::Blur { src, .. }
            | PassKind::EdtColumns { src, .. }
            | PassKind::EdtRows { src }
            | PassKind::Thermal { src, .. } => *src = f(*src),
            PassKind::Hydraulic { state, flux, .. } => {
                *state = f(*state);
                if let Some(q) = flux {
                    *q = f(*q);
                }
            }
        }
    }

    /// What the pass computes, in one line, for `isoline ir` (`eval`,
    /// `blur x gaussian radius=0.01`, …).
    pub fn describe(&self) -> String {
        match &self.kind {
            PassKind::Eval(_) => "eval".into(),
            PassKind::Image(img) => format!("image {:016x}", img.hash),
            PassKind::Blur {
                axis, kind, radius, ..
            } => format!("blur {} {kind} radius={radius}", axis.name()),
            PassKind::EdtColumns { threshold, .. } => {
                format!("distance columns threshold={threshold}")
            }
            PassKind::EdtRows { .. } => "distance rows".into(),
            PassKind::Thermal { stage, args, .. } => format!(
                "thermal {} talus={} rate={} scale={}",
                stage.name(),
                args.talus,
                args.rate,
                args.scale
            ),
            PassKind::Hydraulic {
                stage, step, args, ..
            } => format!(
                "hydraulic {} step={step} rain={} capacity={} dissolve={} deposit={} \
                 evaporate={} scale={} seed={}",
                stage.name(),
                args.rain,
                args.capacity,
                args.dissolve,
                args.deposit,
                args.evaporate,
                args.scale,
                args.seed
            ),
        }
    }
}

/// A compiled graph as a stage DAG (docs/design/passes.md): `passes` in topological order
/// (each reads only earlier ones), then `main`, which produces the outputs
/// and may read any pass. Stage `k < passes.len()` is pass `k`; stage
/// `passes.len()` is `main`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Staged {
    pub passes: Vec<Pass>,
    pub main: Program,
}

impl From<Program> for Staged {
    /// A graph without passes: one stage, exactly `main`.
    fn from(main: Program) -> Staged {
        Staged {
            passes: Vec::new(),
            main,
        }
    }
}

impl Staged {
    /// Has this graph no passes (one stage, today's [`Program`])?
    pub fn is_single(&self) -> bool {
        self.passes.is_empty()
    }

    /// The passes that stage `stage` reads (`passes.len()` is `main`).
    pub fn stage_reads(&self, stage: usize) -> Vec<PassId> {
        match self.passes.get(stage) {
            Some(p) => p.passes_read(),
            None => self.main.passes_read(),
        }
    }

    /// For each pass, the last stage that reads it, after which its
    /// texture can be freed (liveness over the DAG, docs/design/passes.md).
    pub fn last_use(&self) -> Vec<usize> {
        let mut last = vec![0; self.passes.len()];
        for stage in 0..=self.passes.len() {
            for p in self.stage_reads(stage) {
                last[p as usize] = stage;
            }
        }
        last
    }

    /// Check the invariants every backend relies on: each stage reads only
    /// earlier passes, and only channels they have; every pass has 1–4
    /// channels, a non-empty grid and one output of that many channels;
    /// every stage has the same uniform slots.
    pub fn validate(&self) -> Result<(), String> {
        let n = self.passes.len();
        for stage in 0..=n {
            let (name, prog) = match self.passes.get(stage) {
                Some(p) => match &p.kind {
                    PassKind::Eval(prog) => (format!("pass {stage} (`{}`)", p.name), prog),
                    _ => continue,
                },
                None => ("main".to_string(), &self.main),
            };
            for op in &prog.ops {
                let (Op::Sample { pass, chan, .. } | Op::Load { pass, chan }) = *op else {
                    continue;
                };
                if pass as usize >= stage {
                    return Err(format!("{name} reads pass {pass}, which is not earlier"));
                }
                if chan >= self.passes[pass as usize].channels {
                    return Err(format!("{name} reads channel {chan} of pass {pass}"));
                }
            }
            if prog.uniforms != self.main.uniforms {
                return Err(format!("{name} has different uniform slots from main"));
            }
        }
        for (k, p) in self.passes.iter().enumerate() {
            if !(1..=4).contains(&p.channels) {
                return Err(format!("pass {k} has {} channels", p.channels));
            }
            if matches!(p.res, Res::Fixed(0) | Res::Size(0, _) | Res::Size(_, 0)) {
                return Err(format!("pass {k} has an empty grid"));
            }
            let prog = match &p.kind {
                PassKind::Eval(prog) => prog,
                PassKind::Image(img) => {
                    if p.channels as usize != ImageData::CHANNELS
                        || p.res != Res::Size(img.width, img.height)
                    {
                        return Err(format!("image pass {k} does not match its image"));
                    }
                    continue;
                }
                kernel => {
                    self.validate_kernel(k, p, kernel)?;
                    continue;
                }
            };
            if prog.outputs.len() != 1 || prog.channel_count() != p.channels as usize {
                return Err(format!(
                    "pass {k} must have one output of {} channels",
                    p.channels
                ));
            }
        }
        Ok(())
    }

    fn validate_kernel(&self, k: usize, p: &Pass, kind: &PassKind) -> Result<(), String> {
        let (src, scalars, channels): (PassId, Vec<Scalar>, Option<(u8, u8)>) = match kind {
            PassKind::Blur { src, radius, .. } => (*src, vec![*radius], None),
            PassKind::EdtColumns { src, threshold } => (*src, vec![*threshold], Some((1, 1))),
            PassKind::EdtRows { src } => (*src, vec![], Some((1, 1))),
            PassKind::Thermal { src, stage, args } => {
                let ch = match stage {
                    ThermalStage::Outflow => (1, 2),
                    ThermalStage::Apply => (2, 1),
                };
                (*src, args.scalars().to_vec(), Some(ch))
            }
            PassKind::Hydraulic { state, args, .. } => {
                (*state, args.scalars().to_vec(), Some((4, 4)))
            }
            PassKind::Eval(_) | PassKind::Image(_) => return Ok(()),
        };
        let earlier = |q: PassId| {
            self.passes
                .get(q as usize)
                .filter(|_| (q as usize) < k)
                .ok_or_else(|| format!("pass {k} reads pass {q}, which is not earlier"))
        };
        let s = earlier(src)?;
        for q in p.passes_read() {
            let r = earlier(q)?;
            if r.res != p.res || r.addr != p.addr {
                return Err(format!("pass {k} is not on the grid of the pass it reads"));
            }
            if matches!(kind, PassKind::Hydraulic { .. }) && r.channels != 4 {
                return Err(format!("pass {k} has the wrong channels for its kernel"));
            }
        }
        let ok = match channels {
            None => s.channels == p.channels,
            Some((a, b)) => s.channels == a && p.channels == b,
        };
        if !ok {
            return Err(format!("pass {k} has the wrong channels for its kernel"));
        }
        let kind_of = |q: PassId| &self.passes[q as usize].kind;
        match kind {
            PassKind::EdtRows { .. } if !matches!(s.kind, PassKind::EdtColumns { .. }) => {
                return Err(format!("pass {k} must read a distance column pass"));
            }
            PassKind::Thermal {
                stage: ThermalStage::Apply,
                ..
            } if !matches!(
                s.kind,
                PassKind::Thermal {
                    stage: ThermalStage::Outflow,
                    ..
                }
            ) =>
            {
                return Err(format!("pass {k} must read a thermal outflow pass"));
            }
            PassKind::Hydraulic {
                stage, flux, args, ..
            } => {
                let flux_ok = match flux {
                    None => *stage == HydraulicStage::Flux,
                    Some(f) => matches!(
                        kind_of(*f),
                        PassKind::Hydraulic {
                            stage: HydraulicStage::Flux,
                            ..
                        }
                    ),
                };
                if !flux_ok {
                    return Err(format!("pass {k} must read a hydraulic flux pass"));
                }
                if !matches!(args.seed, Scalar::Const(_)) {
                    return Err(format!("pass {k} has a seed that is not a constant"));
                }
            }
            _ => {}
        }
        for scalar in scalars {
            if let Scalar::Slot(slot) = scalar
                && slot as usize >= self.main.uniforms.len()
            {
                return Err(format!(
                    "pass {k} reads uniform slot {slot}, which is not there"
                ));
            }
        }
        Ok(())
    }

    /// Restrict the outputs to `names` (in that order), then drop the passes
    /// they no longer reach (`--only`, thumbnails).
    pub fn select_outputs(&self, names: &[&str]) -> Staged {
        Staged {
            passes: self.passes.clone(),
            main: self.main.select_outputs(names),
        }
        .prune()
    }

    /// Drop the passes the outputs do not reach and renumber the rest.
    pub fn prune(mut self) -> Staged {
        let n = self.passes.len();
        let mut live = vec![false; n];
        for p in self.main.passes_read() {
            live[p as usize] = true;
        }
        for k in (0..n).rev() {
            if live[k] {
                for q in self.passes[k].passes_read() {
                    live[q as usize] = true;
                }
            }
        }
        let mut remap = vec![PassId::MAX; n];
        let mut passes = Vec::new();
        for (k, mut pass) in std::mem::take(&mut self.passes).into_iter().enumerate() {
            if live[k] {
                remap[k] = passes.len() as PassId;
                pass.map_reads(|q| remap[q as usize]);
                passes.push(pass);
            }
        }
        self.main.map_passes(|q| remap[q as usize]);
        self.passes = passes;
        self
    }

    /// Set every stage's uniform slots to `values`.
    pub fn set_uniforms(&mut self, values: &[f32]) {
        for p in &mut self.passes {
            if let Some(prog) = p.program_mut() {
                prog.uniforms = values.to_vec();
            }
        }
        self.main.uniforms = values.to_vec();
    }
}

impl fmt::Display for Staged {
    /// A graph without passes prints exactly as its [`Program`]. Otherwise
    /// each pass is a header followed by its program (docs/design/passes.md), then `main`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_single() {
            return self.main.fmt(f);
        }
        for (k, p) in self.passes.iter().enumerate() {
            if let PassKind::Image(img) = &p.kind {
                // The content hash (in `describe`) brings the image's bytes
                // into build stamps (docs/guides/cli.md), which hash this text.
                writeln!(
                    f,
                    "pass {k} · {:?} · {} {} · {}",
                    img.name,
                    p.res,
                    p.addr.name(),
                    p.describe()
                )?;
                writeln!(f)?;
                continue;
            }
            write!(
                f,
                "pass {k} · {} · {} {} · {}",
                p.name,
                p.res,
                p.addr.name(),
                p.describe()
            )?;
            let reads = p.passes_read();
            if !reads.is_empty() {
                let r: Vec<String> = reads.iter().map(|q| format!("pass {q}")).collect();
                write!(f, " ← {}", r.join(", "))?;
            }
            writeln!(f)?;
            if let Some(prog) = p.program() {
                prog.fmt(f)?;
            }
            writeln!(f)?;
        }
        writeln!(f, "main")?;
        self.main.fmt(f)
    }
}

/// Dead-code elimination + dense renumbering, preserving topological order.
/// Uniform slots keep their numbers (a dead slot is just never loaded).
fn dce(ops: &[Op], mut outputs: Vec<Output>, uniforms: Vec<f32>) -> Program {
    let mut live = vec![false; ops.len()];
    for o in &outputs {
        for &r in &o.regs {
            live[r as usize] = true;
        }
    }
    for i in (0..ops.len()).rev() {
        if live[i] {
            ops[i].for_each_operand(|r| live[r as usize] = true);
        }
    }
    let mut remap = vec![Reg::MAX; ops.len()];
    let mut out_ops = Vec::with_capacity(live.iter().filter(|&&l| l).count());
    for (i, op) in ops.iter().enumerate() {
        if live[i] {
            remap[i] = out_ops.len() as Reg;
            out_ops.push(op.map_operands(|r| remap[r as usize]));
        }
    }
    for o in &mut outputs {
        for r in &mut o.regs {
            *r = remap[*r as usize];
        }
    }
    Program {
        ops: out_ops,
        outputs,
        uniforms,
    }
}

impl fmt::Display for UnOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = format!("{self:?}").to_lowercase();
        f.write_str(&s)
    }
}

impl fmt::Display for BinOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = format!("{self:?}").to_lowercase();
        f.write_str(&s)
    }
}

impl fmt::Display for TernOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = format!("{self:?}").to_lowercase();
        f.write_str(&s)
    }
}

/// Formats an `f32` so that it round-trips exactly (and always has a `.` or exponent).
pub fn fmt_f32(c: f32) -> String {
    if c.is_nan() {
        return "nan".into();
    }
    if c.is_infinite() {
        return if c > 0.0 { "inf".into() } else { "-inf".into() };
    }
    let s = format!("{c:?}");
    if s.contains('.') || s.contains('e') {
        s
    } else {
        format!("{s}.0")
    }
}

impl fmt::Display for Program {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, op) in self.ops.iter().enumerate() {
            write!(f, "r{i:<5} = ")?;
            match op {
                Op::Const(c) => writeln!(f, "const {}", fmt_f32(*c))?,
                Op::Param(i) => writeln!(f, "uniform u{i}")?,
                Op::CoordU => writeln!(f, "coord.u")?,
                Op::CoordV => writeln!(f, "coord.v")?,
                Op::Un(o, a) => writeln!(f, "{o} r{a}")?,
                Op::Bin(o, a, b) => writeln!(f, "{o} r{a}, r{b}")?,
                Op::Tern(o, a, b, c) => writeln!(f, "{o} r{a}, r{b}, r{c}")?,
                Op::Intr(i, args) => {
                    write!(f, "{} ", i.name())?;
                    let a: Vec<String> =
                        args[..i.arity()].iter().map(|r| format!("r{r}")).collect();
                    writeln!(f, "{}", a.join(", "))?;
                }
                Op::Sample { pass, chan, u, v } => writeln!(f, "sample p{pass}.{chan} r{u}, r{v}")?,
                Op::Load { pass, chan } => writeln!(f, "load p{pass}.{chan}")?,
            }
        }
        for o in &self.outputs {
            let regs: Vec<String> = o.regs.iter().map(|r| format!("r{r}")).collect();
            writeln!(f, "out {}: {} = ({})", o.name, o.ty, regs.join(", "))?;
        }
        for (i, u) in self.uniforms.iter().enumerate() {
            writeln!(f, "u{i} = {}", fmt_f32(*u))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cse_and_commutativity() {
        let mut b = Builder::new();
        let u = b.coord_u();
        let v = b.coord_v();
        let x = b.bin(BinOp::Add, u, v);
        let y = b.bin(BinOp::Add, v, u);
        assert_eq!(x, y);
        let s1 = b.un(UnOp::Sin, x);
        let s2 = b.un(UnOp::Sin, y);
        assert_eq!(s1, s2);
    }

    #[test]
    fn constant_folding() {
        let mut b = Builder::new();
        let two = b.constant(2.0);
        let three = b.constant(3.0);
        let p = b.bin(BinOp::Pow, two, three);
        assert_eq!(b.const_value(p), Some(8.0));
        let h = b.intr(Intrinsic::Hash, &[two, three, two]);
        assert!(b.const_value(h).is_some());
    }

    #[test]
    fn identities() {
        let mut b = Builder::new();
        let u = b.coord_u();
        let one = b.constant(1.0);
        let zero = b.constant(0.0);
        let nzero = b.constant(-0.0);
        assert_eq!(b.bin(BinOp::Mul, u, one), u);
        assert_eq!(b.bin(BinOp::Add, u, nzero), u);
        // x + 0.0 is not folded (sign of zero), x * 0 is not folded (NaN/inf).
        assert_ne!(b.bin(BinOp::Add, u, zero), u);
        let m = b.bin(BinOp::Mul, u, zero);
        assert!(b.const_value(m).is_none());
        let n = b.un(UnOp::Neg, u);
        assert_eq!(b.un(UnOp::Neg, n), u);
    }

    #[test]
    fn dce_renumbers() {
        let mut b = Builder::new();
        let u = b.coord_u();
        let v = b.coord_v();
        let _dead = b.un(UnOp::Sin, v);
        let c = b.constant(2.0);
        let live = b.bin(BinOp::Mul, u, c);
        let p = b.finish(vec![Output {
            name: "o".into(),
            ty: Type::Float,
            regs: vec![live],
        }]);
        assert_eq!(p.ops.len(), 3);
        assert_eq!(p.outputs[0].regs, vec![2]);
        assert_eq!(p.eval_at(0.25, 0.0)[0][0], 0.5);
    }

    #[test]
    fn uniform_slots_are_not_folded() {
        let mut b = Builder::new();
        let u = b.coord_u();
        let k = b.param(3.0);
        let two = b.constant(2.0);
        // A slot is opaque: `k * 2` stays an op, though `k` holds a constant.
        let k2 = b.bin(BinOp::Mul, k, two);
        assert!(b.const_value(k2).is_none());
        let x = b.bin(BinOp::Mul, u, k2);
        let p = b.finish(vec![Output {
            name: "o".into(),
            ty: Type::Float,
            regs: vec![x],
        }]);
        assert_eq!(p.uniforms, vec![3.0]);
        assert_eq!(p.eval_at(0.5, 0.0)[0][0], 3.0);
        let mut q = p.clone();
        q.uniforms[0] = 5.0;
        assert!(p.same_structure(&q));
        assert_ne!(p, q);
        assert_eq!(q.eval_at(0.5, 0.0)[0][0], 5.0);
        assert!(p.to_string().contains("uniform u0"), "{p}");
    }

    fn out(name: &str, ty: Type, regs: Vec<Reg>) -> Output {
        Output {
            name: name.into(),
            ty,
            regs,
        }
    }

    /// `h = sin(u·7) + v` as a pass at `res`; returns the builder, the pass
    /// and the coordinate registers.
    fn with_pass(res: Res) -> (Builder, PassId, Reg, Reg) {
        let mut b = Builder::new();
        let u = b.coord_u();
        let v = b.coord_v();
        let seven = b.constant(7.0);
        let x = b.bin(BinOp::Mul, u, seven);
        let s = b.un(UnOp::Sin, x);
        let h = b.bin(BinOp::Add, s, v);
        let p = b.eval_pass("h", Type::Float, vec![h], res, Addr::Wrap);
        (b, p, u, v)
    }

    #[test]
    fn single_stage_is_todays_program() {
        let build = || {
            let mut b = Builder::new();
            let u = b.coord_u();
            let k = b.param(2.0);
            let x = b.bin(BinOp::Mul, u, k);
            (b, x)
        };
        let (b, x) = build();
        let p = b.finish(vec![out("o", Type::Float, vec![x])]);
        let (b, x) = build();
        let s = b.finish_staged(vec![out("o", Type::Float, vec![x])]);
        assert!(s.is_single());
        assert_eq!(s.main, p);
        assert_eq!(s, Staged::from(p.clone()));
        assert_eq!(s.to_string(), p.to_string());
        assert_eq!(s.validate(), Ok(()));
    }

    #[test]
    fn passes_are_hash_consed() {
        let (mut b, p, _, _) = with_pass(Res::Fixed(64));
        let u = b.coord_u();
        let v = b.coord_v();
        let seven = b.constant(7.0);
        let x = b.bin(BinOp::Mul, seven, u);
        let s = b.un(UnOp::Sin, x);
        let h = b.bin(BinOp::Add, v, s);
        // The same IR, resolution and addressing: the same pass, whatever its name.
        assert_eq!(
            b.eval_pass("other", Type::Float, vec![h], Res::Fixed(64), Addr::Wrap),
            p
        );
        // A different grid or addressing is a different pass.
        assert_ne!(
            b.eval_pass("h", Type::Float, vec![h], Res::Fixed(32), Addr::Wrap),
            p
        );
        assert_ne!(
            b.eval_pass("h", Type::Float, vec![h], Res::Fixed(64), Addr::Clamp),
            p
        );
        // Reads are hash-consed like any op.
        let a = b.sample(p, 0, v, u);
        assert_eq!(b.sample(p, 0, v, u), a);
        assert_ne!(b.sample(p, 0, u, v), a);
        assert_eq!(b.load(p, 0), b.load(p, 0));
    }

    #[test]
    fn read_is_a_load_only_when_aligned() {
        let (mut b, p, u, v) = with_pass(Res::Auto);
        let l = b.read(p, 0, u, v, Res::Auto);
        assert_eq!(b.op(l), Op::Load { pass: p, chan: 0 });
        // Another grid, or another coordinate: a bilinear sample.
        let s = b.read(p, 0, u, v, Res::Fixed(512));
        assert!(matches!(b.op(s), Op::Sample { .. }));
        let half = b.constant(0.5);
        let q = b.bin(BinOp::Mul, u, half);
        let s = b.read(p, 0, q, v, Res::Auto);
        assert_eq!(
            b.op(s),
            Op::Sample {
                pass: p,
                chan: 0,
                u: q,
                v
            }
        );
        // Sampling is never constant-folded, even at a constant coordinate.
        let c = b.sample(p, 0, half, half);
        assert!(b.const_value(c).is_none());
    }

    #[test]
    #[should_panic(expected = "finish_staged")]
    fn finish_refuses_pass_reads() {
        let (mut b, p, _, _) = with_pass(Res::Auto);
        let l = b.load(p, 0);
        b.finish(vec![out("o", Type::Float, vec![l])]);
    }

    #[test]
    #[should_panic(expected = "no channel 1")]
    fn reads_check_the_channel() {
        let (mut b, p, _, _) = with_pass(Res::Auto);
        b.load(p, 1);
    }

    #[test]
    fn finish_staged_keeps_only_reachable_passes() {
        let (mut b, p0, u, v) = with_pass(Res::Fixed(32));
        // A dead pass in between, then a pass reading p0 (vec2), then main.
        let dead = b.eval_pass("dead", Type::Float, vec![u], Res::Auto, Addr::Clamp);
        let s0 = b.sample(p0, 0, v, u);
        let p2 = b.eval_pass("uv_h", Type::Vec2, vec![s0, u], Res::Fixed(16), Addr::Clamp);
        let a = b.sample(p2, 1, u, v);
        let c = b.load(p0, 0);
        let o = b.bin(BinOp::Add, a, c);
        let _dead_read = b.load(dead, 0);
        let s = b.finish_staged(vec![out("o", Type::Float, vec![o])]);
        assert_eq!(s.validate(), Ok(()));
        assert_eq!(s.passes.len(), 2);
        assert_eq!(s.passes[0].name, "h");
        assert_eq!(s.passes[1].name, "uv_h");
        assert_eq!(s.passes[1].channels, 2);
        assert_eq!(s.passes[1].res, Res::Fixed(16));
        assert_eq!(s.passes[1].addr, Addr::Clamp);
        // `uv_h` was pass 2 in the builder and is pass 1 now.
        assert_eq!(s.stage_reads(1), vec![0]);
        assert_eq!(s.stage_reads(2), vec![0, 1]);
        assert_eq!(s.last_use(), vec![2, 2]);
        let PassKind::Eval(prog) = &s.passes[1].kind else {
            panic!("an eval pass")
        };
        assert_eq!(prog.outputs[0].regs.len(), 2);
        // Each stage keeps only its own ops: `h`'s sine is not in `main`.
        assert!(
            !s.main
                .ops
                .iter()
                .any(|op| matches!(op, Op::Un(UnOp::Sin, _)))
        );
        let text = s.to_string();
        assert!(text.contains("pass 0 · h · 32² wrap · eval\n"), "{text}");
        assert!(
            text.contains("pass 1 · uv_h · 16² clamp · eval ← pass 0\n"),
            "{text}"
        );
        assert!(text.contains("\nmain\n"), "{text}");
        assert!(text.contains("sample p1.1 r0, r1"), "{text}");
        assert!(text.contains("load p0.0"), "{text}");
    }

    #[test]
    fn select_outputs_prunes_passes() {
        let (mut b, p0, u, v) = with_pass(Res::Auto);
        let p1 = b.eval_pass("u", Type::Float, vec![u], Res::Fixed(8), Addr::Wrap);
        let a = b.load(p0, 0);
        let c = b.sample(p1, 0, u, v);
        let s = b.finish_staged(vec![
            out("a", Type::Float, vec![a]),
            out("c", Type::Float, vec![c]),
        ]);
        assert_eq!(s.passes.len(), 2);
        let only_c = s.select_outputs(&["c"]);
        assert_eq!(only_c.passes.len(), 1);
        assert_eq!(only_c.passes[0].name, "u");
        assert_eq!(only_c.main.passes_read(), vec![0]);
        assert_eq!(only_c.validate(), Ok(()));
        let only_a = s.select_outputs(&["a"]);
        assert_eq!(only_a.passes.len(), 1);
        assert_eq!(only_a.passes[0].name, "h");
    }

    #[test]
    fn stages_share_uniform_slots() {
        let mut b = Builder::new();
        let u = b.coord_u();
        let k = b.param(3.0);
        let x = b.bin(BinOp::Mul, u, k);
        let p = b.eval_pass("x", Type::Float, vec![x], Res::Auto, Addr::Wrap);
        let j = b.param(0.5);
        let l = b.load(p, 0);
        let o = b.bin(BinOp::Add, l, j);
        let mut s = b.finish_staged(vec![out("o", Type::Float, vec![o])]);
        let PassKind::Eval(prog) = &s.passes[0].kind else {
            panic!("an eval pass")
        };
        assert_eq!(prog.uniforms, vec![3.0, 0.5]);
        assert_eq!(s.main.uniforms, vec![3.0, 0.5]);
        s.set_uniforms(&[4.0, 1.0]);
        assert_eq!(s.validate(), Ok(()));
        s.main.uniforms[0] = 9.0;
        assert!(s.validate().is_err());
    }

    #[test]
    fn validate_catches_bad_dags() {
        let (mut b, p, _, _) = with_pass(Res::Auto);
        let l = b.load(p, 0);
        let good = b.finish_staged(vec![out("o", Type::Float, vec![l])]);
        assert_eq!(good.validate(), Ok(()));
        // A pass reading itself.
        let mut bad = good.clone();
        let PassKind::Eval(prog) = &mut bad.passes[0].kind else {
            panic!("an eval pass")
        };
        prog.ops.push(Op::Load { pass: 0, chan: 0 });
        assert!(bad.validate().unwrap_err().contains("not earlier"));
        // A channel the pass does not have.
        let mut bad = good.clone();
        bad.main.ops[0] = Op::Load { pass: 0, chan: 2 };
        assert!(bad.validate().unwrap_err().contains("channel 2"));
        // An empty grid.
        let mut bad = good;
        bad.passes[0].res = Res::Fixed(0);
        assert!(bad.validate().unwrap_err().contains("empty grid"));
    }

    #[test]
    fn image_passes_are_shared_pruned_and_printed() {
        let img = Arc::new(ImageData::new("a.png", 3, 2, vec![0.5; 24], 0xabc));
        let other = Arc::new(ImageData::new("b.png", 1, 1, vec![1.0; 4], 0xdef));
        let mut b = Builder::new();
        let (u, v) = (b.coord_u(), b.coord_v());
        let p = b.image_pass(&img, Addr::Wrap);
        // The same image and addressing is one pass; another addressing is not.
        assert_eq!(b.image_pass(&img, Addr::Wrap), p);
        let q = b.image_pass(&img, Addr::Clamp);
        assert_ne!(q, p);
        let unused = b.image_pass(&other, Addr::Wrap);
        assert!(b.is_image_pass(p) && b.is_image_pass(unused));
        assert_eq!(b.pass_res(p), Res::Size(3, 2));
        let s0 = b.sample(p, 3, u, v);
        let s1 = b.read(q, 0, u, v, Res::Auto);
        let s = b.finish_staged(vec![out("o", Type::Vec2, vec![s0, s1])]);
        // The unread image is dropped.
        assert_eq!(s.passes.len(), 2);
        assert_eq!(s.validate(), Ok(()));
        assert!(matches!(&s.passes[0].kind, PassKind::Image(d) if d.hash == 0xabc));
        assert_eq!(s.passes[0].program(), None);
        let text = s.to_string();
        assert!(
            text.contains("pass 0 · \"a.png\" · 3×2 wrap · image 0000000000000abc"),
            "{text}"
        );
        assert!(text.contains("pass 1 · \"a.png\" · 3×2 clamp"), "{text}");
        // An image pass whose size disagrees with its image is invalid.
        let mut bad = s.clone();
        bad.passes[0].res = Res::Size(2, 3);
        assert!(bad.validate().is_err());
        assert_eq!(Res::Size(3, 2).texel((0.1, 0.1)), (1.0 / 3.0, 0.5));
    }

    #[test]
    fn eval_at_with_reads_textures() {
        let mut b = Builder::new();
        let u = b.coord_u();
        let p = b.eval_pass("u", Type::Float, vec![u], Res::Fixed(2), Addr::Clamp);
        let v = b.coord_v();
        let s = b.sample(p, 0, u, v);
        let l = b.load(p, 0);
        let staged = b.finish_staged(vec![out("o", Type::Vec2, vec![s, l])]);
        let t = Texture::new(2, 2, 1, Addr::Clamp, vec![1.0, 3.0, 1.0, 3.0]);
        let r = staged.main.eval_at_with(0.5, 0.5, &[Some(&t)]);
        assert_eq!(r, vec![vec![2.0, 3.0]]);
    }
}
