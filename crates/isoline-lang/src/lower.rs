//! Lowering of the typed tree to scalar SSA IR.
//!
//! Vectors are scalarised into up to four registers ([`V`]). Lets are lowered
//! lazily and memoised per `(let, coordinate)` pair; `at()` and other field
//! builtins re-lower sub-expressions with a different coordinate binding.
//!
//! Blocks need nothing here (docs/DESIGN.md §5.7.6): the checker turns every
//! block input, body `let` and output into an ordinary let, so a block is
//! inlined, each output is computed once per coordinate however often it is
//! used, and `at()` re-evaluates a block (inputs included) at the new
//! coordinate. A block graph and its flat equivalent lower to identical IR
//! (`tests/blocks.rs`).

use std::collections::{HashMap, HashSet};

use isoline_core::{BinOp, Builder, Output, Program, Reg, TernOp, Type, UnOp};

use crate::ast::BinaryOp;
use crate::builtins::{Kind, Param};
use crate::check::{Checked, TArg, TCall, TExpr, TKind};
use crate::diag::{Diagnostic, Span};

/// A scalarised value: `n` registers (1–4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct V {
    pub r: [Reg; 4],
    pub n: u8,
}

impl V {
    pub fn scalar(r: Reg) -> V {
        V { r: [r; 4], n: 1 }
    }

    pub fn from_slice(regs: &[Reg]) -> V {
        let mut r = [regs[0]; 4];
        r[..regs.len()].copy_from_slice(regs);
        V {
            r,
            n: regs.len() as u8,
        }
    }

    pub fn len(self) -> usize {
        self.n as usize
    }

    pub fn is_empty(self) -> bool {
        self.n == 0
    }

    /// Component `i`, splatting scalars.
    pub fn get(self, i: usize) -> Reg {
        if self.n == 1 { self.r[0] } else { self.r[i] }
    }

    pub fn x(self) -> Reg {
        self.r[0]
    }

    pub fn y(self) -> Reg {
        self.get(1)
    }

    pub fn regs(&self) -> &[Reg] {
        &self.r[..self.n as usize]
    }
}

pub struct Lowerer<'a> {
    pub b: Builder,
    coord: (Reg, Reg),
    memo: HashMap<(usize, Reg, Reg), V>,
    lets: &'a [TExpr],
    pub tile: bool,
    graph_seed: i64,
    cli_seed: i64,
    pub texel: (f32, f32),
    pub diags: Vec<Diagnostic>,
    seen: HashSet<(&'static str, Span)>,
}

/// Lower a checked graph to an optimised program.
pub fn lower(
    checked: &Checked,
    width: u32,
    height: u32,
    cli_seed: i64,
) -> (Program, Vec<Diagnostic>) {
    let mut lw = Lowerer::new(checked, width, height, cli_seed);
    let mut outputs = Vec::new();
    for o in &checked.outputs {
        let val = lw.expr(&o.value);
        let val = lw.convert(val, o.ty.components());
        outputs.push(Output {
            name: o.name.clone(),
            ty: o.ty,
            regs: val.regs().to_vec(),
        });
    }
    let Lowerer { b, diags, .. } = lw;
    (b.finish(outputs), diags)
}

/// Lower the values of some lets (by index into [`Checked::lets`]) as the
/// outputs of a separate program, each named by its pair's string; used for
/// the editor's node thumbnails (#14). The main program from [`lower`] is
/// untouched: this is a second, independent lowering of the same tree.
pub fn lower_lets(
    checked: &Checked,
    lets: &[(String, usize)],
    width: u32,
    height: u32,
    cli_seed: i64,
) -> Program {
    let mut lw = Lowerer::new(checked, width, height, cli_seed);
    let mut outputs = Vec::new();
    for (name, i) in lets {
        let Some(e) = checked.lets.get(*i) else {
            continue;
        };
        let ty = if e.ty == Type::Int { Type::Float } else { e.ty };
        let val = lw.expr(&TExpr {
            kind: TKind::Let(*i),
            ty: e.ty,
            span: e.span,
            konst: None,
        });
        let val = lw.convert(val, ty.components());
        outputs.push(Output {
            name: name.clone(),
            ty,
            regs: val.regs().to_vec(),
        });
    }
    lw.b.finish(outputs)
}

impl<'a> Lowerer<'a> {
    fn new(checked: &'a Checked, width: u32, height: u32, cli_seed: i64) -> Lowerer<'a> {
        let mut b = Builder::new();
        let u = b.coord_u();
        let v = b.coord_v();
        Lowerer {
            b,
            coord: (u, v),
            memo: HashMap::new(),
            lets: &checked.lets,
            tile: checked.tile,
            graph_seed: checked.seed,
            cli_seed,
            texel: (1.0 / width.max(1) as f32, 1.0 / height.max(1) as f32),
            diags: Vec::new(),
            seen: HashSet::new(),
        }
    }

    pub fn c(&mut self, x: f32) -> Reg {
        self.b.constant(x)
    }

    pub fn coord(&self) -> (Reg, Reg) {
        self.coord
    }

    /// Emit a warning once per `(code, span)` (lowering may visit a node many times).
    pub fn warn(&mut self, code: &'static str, span: Span, msg: String, label: String) {
        if self.seen.insert((code, span)) {
            self.diags
                .push(Diagnostic::warning(code, msg).at(span, label));
        }
    }

    /// Effective seed constant: `(graph*7919 + cli*104729 + node) mod 2^24`.
    pub fn seed(&mut self, node: i64) -> Reg {
        let s = (self.graph_seed.wrapping_mul(7919))
            .wrapping_add(self.cli_seed.wrapping_mul(104_729))
            .wrapping_add(node)
            .rem_euclid(1 << 24);
        self.c(s as f32)
    }

    // ---- scalar helpers ----
    pub fn un(&mut self, op: UnOp, a: Reg) -> Reg {
        self.b.un(op, a)
    }
    pub fn bin(&mut self, op: BinOp, a: Reg, b: Reg) -> Reg {
        self.b.bin(op, a, b)
    }
    pub fn tern(&mut self, op: TernOp, a: Reg, b: Reg, c: Reg) -> Reg {
        self.b.tern(op, a, b, c)
    }
    pub fn add(&mut self, a: Reg, b: Reg) -> Reg {
        self.b.bin(BinOp::Add, a, b)
    }
    pub fn sub(&mut self, a: Reg, b: Reg) -> Reg {
        self.b.bin(BinOp::Sub, a, b)
    }
    pub fn mul(&mut self, a: Reg, b: Reg) -> Reg {
        self.b.bin(BinOp::Mul, a, b)
    }
    pub fn div(&mut self, a: Reg, b: Reg) -> Reg {
        self.b.bin(BinOp::Div, a, b)
    }
    pub fn min(&mut self, a: Reg, b: Reg) -> Reg {
        self.b.bin(BinOp::Min, a, b)
    }
    pub fn max(&mut self, a: Reg, b: Reg) -> Reg {
        self.b.bin(BinOp::Max, a, b)
    }
    pub fn neg(&mut self, a: Reg) -> Reg {
        self.b.un(UnOp::Neg, a)
    }
    pub fn abs(&mut self, a: Reg) -> Reg {
        self.b.un(UnOp::Abs, a)
    }
    pub fn sqrt(&mut self, a: Reg) -> Reg {
        self.b.un(UnOp::Sqrt, a)
    }
    pub fn floor(&mut self, a: Reg) -> Reg {
        self.b.un(UnOp::Floor, a)
    }
    pub fn fract(&mut self, a: Reg) -> Reg {
        self.b.un(UnOp::Fract, a)
    }
    pub fn mix(&mut self, a: Reg, b: Reg, t: Reg) -> Reg {
        self.b.tern(TernOp::Mix, a, b, t)
    }
    pub fn clamp(&mut self, x: Reg, lo: Reg, hi: Reg) -> Reg {
        self.b.tern(TernOp::Clamp, x, lo, hi)
    }
    pub fn clamp01(&mut self, x: Reg) -> Reg {
        let (z, o) = (self.c(0.0), self.c(1.0));
        self.clamp(x, z, o)
    }
    pub fn addc(&mut self, a: Reg, k: f32) -> Reg {
        let k = self.c(k);
        self.add(a, k)
    }
    pub fn mulc(&mut self, a: Reg, k: f32) -> Reg {
        let k = self.c(k);
        self.mul(a, k)
    }
    /// `k - a`
    pub fn rsubc(&mut self, k: f32, a: Reg) -> Reg {
        let k = self.c(k);
        self.sub(k, a)
    }
    pub fn length2(&mut self, x: Reg, y: Reg) -> Reg {
        let xx = self.mul(x, x);
        let yy = self.mul(y, y);
        let s = self.add(xx, yy);
        self.sqrt(s)
    }

    // ---- vector helpers ----
    pub fn vmap(&mut self, a: V, mut f: impl FnMut(&mut Self, Reg) -> Reg) -> V {
        let mut r = [0; 4];
        for (i, slot) in r.iter_mut().enumerate().take(a.len()) {
            *slot = f(self, a.r[i]);
        }
        V::from_slice(&r[..a.len()])
    }

    /// Component-wise binary op with scalar splatting.
    pub fn vzip(&mut self, a: V, b: V, mut f: impl FnMut(&mut Self, Reg, Reg) -> Reg) -> V {
        let n = a.len().max(b.len());
        let mut r = [0; 4];
        for (i, slot) in r.iter_mut().enumerate().take(n) {
            *slot = f(self, a.get(i), b.get(i));
        }
        V::from_slice(&r[..n])
    }

    pub fn vzip3(
        &mut self,
        a: V,
        b: V,
        c: V,
        mut f: impl FnMut(&mut Self, Reg, Reg, Reg) -> Reg,
    ) -> V {
        let n = a.len().max(b.len()).max(c.len());
        let mut r = [0; 4];
        for (i, slot) in r.iter_mut().enumerate().take(n) {
            *slot = f(self, a.get(i), b.get(i), c.get(i));
        }
        V::from_slice(&r[..n])
    }

    pub fn dot(&mut self, a: V, b: V) -> Reg {
        let n = a.len().max(b.len());
        let mut acc = self.mul(a.get(0), b.get(0));
        for i in 1..n {
            let p = self.mul(a.get(i), b.get(i));
            acc = self.add(acc, p);
        }
        acc
    }

    /// Splat a scalar to `n` components (or return as-is if it already has `n`).
    pub fn convert(&mut self, v: V, n: usize) -> V {
        if v.len() == n {
            v
        } else if v.len() == 1 {
            V::from_slice(&[v.r[0]; 4][..n])
        } else {
            // Checker guarantees compatible shapes; truncate defensively.
            V::from_slice(&v.r[..n.min(v.len())])
        }
    }

    // ---- expressions ----
    pub fn expr(&mut self, e: &TExpr) -> V {
        if let Some(k) = e.konst
            && e.ty.is_scalar()
        {
            return V::scalar(self.c(k as f32));
        }
        match &e.kind {
            TKind::Number(x) => V::scalar(self.c(*x as f32)),
            TKind::Color(c) => {
                let r = [self.c(c[0]), self.c(c[1]), self.c(c[2]), self.c(c[3])];
                V::from_slice(&r)
            }
            TKind::Vector(v) => {
                let r: Vec<Reg> = v.iter().map(|&x| self.c(x as f32)).collect();
                V::from_slice(&r)
            }
            TKind::Uv => V::from_slice(&[self.coord.0, self.coord.1]),
            TKind::Texel => {
                let (x, y) = self.texel;
                let r = [self.c(x), self.c(y)];
                V::from_slice(&r)
            }
            TKind::Let(i) => {
                let key = (*i, self.coord.0, self.coord.1);
                if let Some(v) = self.memo.get(&key) {
                    return *v;
                }
                let lets = self.lets;
                let v = self.expr(&lets[*i]);
                self.memo.insert(key, v);
                v
            }
            TKind::Cast(inner) => {
                let v = self.expr(inner);
                self.convert(v, e.ty.components())
            }
            TKind::Neg(a) => {
                let a = self.expr(a);
                self.vmap(a, |lw, r| lw.neg(r))
            }
            TKind::Arith(op, a, b) => {
                let a = self.expr(a);
                let b = self.expr(b);
                let op = match op {
                    BinaryOp::Add => BinOp::Add,
                    BinaryOp::Sub => BinOp::Sub,
                    BinaryOp::Mul => BinOp::Mul,
                    BinaryOp::Div => BinOp::Div,
                    BinaryOp::Rem => BinOp::Mod,
                };
                self.vzip(a, b, |lw, x, y| lw.bin(op, x, y))
            }
            TKind::Swizzle(base, comps) => {
                let b = self.expr(base);
                let r: Vec<Reg> = comps.iter().map(|&i| b.get(i as usize)).collect();
                V::from_slice(&r)
            }
            TKind::Call(call) => {
                let v = (call.builtin.lower)(self, call);
                self.convert(v, e.ty.components())
            }
            TKind::Error => V::scalar(self.c(0.0)),
        }
    }

    /// Lower `e` with `uv := (u, v)`.
    pub fn expr_at(&mut self, e: &TExpr, u: Reg, v: Reg) -> V {
        let saved = self.coord;
        self.coord = (u, v);
        let r = self.expr(e);
        self.coord = saved;
        r
    }

    pub fn arg_expr<'c>(&self, call: &'c TCall, i: usize) -> &'c TExpr {
        match &call.args[i] {
            TArg::Expr(e) => e,
            _ => panic!("argument {i} of {} is not an expression", call.builtin.name),
        }
    }

    /// Lower argument `i`, converted to the parameter's type.
    pub fn arg(&mut self, call: &TCall, i: usize) -> V {
        let e = self.arg_expr(call, i);
        let v = self.expr(e);
        let n = param_components(&call.builtin.params[i], call.t);
        self.convert(v, n)
    }

    /// Lower scalar argument `i`.
    pub fn argf(&mut self, call: &TCall, i: usize) -> Reg {
        self.arg(call, i).x()
    }

    /// Compile-time value of argument `i`, if it folded.
    pub fn konst(&self, call: &TCall, i: usize) -> Option<f64> {
        match &call.args[i] {
            TArg::Expr(e) => e.konst,
            _ => None,
        }
    }

    pub fn enum_arg(&self, call: &TCall, i: usize) -> &'static str {
        match &call.args[i] {
            TArg::Enum(s, _) => s,
            _ => panic!("argument {i} of {} is not an enum", call.builtin.name),
        }
    }
}

/// Number of components the lowered value of a parameter should have.
fn param_components(p: &Param, t: Type) -> usize {
    match p.kind {
        Kind::Vec2 => 2,
        Kind::Vec3 => 3,
        Kind::Vec4 | Kind::Color => 4,
        Kind::Generic | Kind::Field => t.components(),
        _ => 1,
    }
}
