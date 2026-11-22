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
//! [`Program::uniforms`] share one GPU pipeline (docs/DESIGN.md §8.1). The
//! builder never folds a slot.

use std::collections::HashMap;
use std::fmt;
use std::hash::{Hash, Hasher};

use crate::types::Type;
use crate::{noise, scalar};

/// A register: the index of the op that defines it.
pub type Reg = u32;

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
    pub fn eval_at(&self, u: f32, v: f32) -> Vec<Vec<f32>> {
        let mut regs = vec![0f32; self.ops.len()];
        for (i, op) in self.ops.iter().enumerate() {
            regs[i] = eval_op(op, &regs, &self.uniforms, u, v);
        }
        self.outputs
            .iter()
            .map(|o| o.regs.iter().map(|&r| regs[r as usize]).collect())
            .collect()
    }
}

#[inline]
fn eval_op(op: &Op, regs: &[f32], uniforms: &[f32], u: f32, v: f32) -> f32 {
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
    }
}

/// Builds a [`Program`], hash-consing and constant-folding every op.
#[derive(Default)]
pub struct Builder {
    ops: Vec<Op>,
    memo: HashMap<Op, Reg>,
    uniforms: Vec<f32>,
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
    pub fn finish(self, outputs: Vec<Output>) -> Program {
        dce(&self.ops, outputs, self.uniforms)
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
}
