//! Lowering of the typed tree to scalar SSA IR.
//!
//! Vectors are scalarised into up to four registers ([`V`]). Lets are lowered
//! lazily and memoised per `(let, coordinate)` pair; `at()` and other field
//! builtins re-lower sub-expressions with a different coordinate binding.
//!
//! Blocks need nothing here (docs/design/compiler.md): the checker turns every
//! block input, body `let` and output into an ordinary let, so a block is
//! inlined, each output is computed once per coordinate however often it is
//! used, and `at()` re-evaluates a block (inputs included) at the new
//! coordinate. A block graph and its flat equivalent lower to identical IR
//! (`tests/blocks.rs`).
//!
//! Params and literals lower in one of two ways ([`Mode`]). [`Mode::Folded`]
//! folds every param and literal into the ops: the canonical program, which
//! the CPU bakes. In [`Mode::Uniform`] every *non-structural* param and
//! every non-structural value written in the source (a number,
//! [`TKind::Literal`]; a colour literal; `hex`'s text) is a uniform slot
//! instead ([`isoline_core::Op::Param`]), so a change to its value keeps the
//! program's structure and the GPU reuses its pipeline
//! (docs/design/compiler.md, #66, #138). A constant sub-expression of such
//! values (`gap * 0.5`) becomes one slot holding the value the checker
//! folded, so the slots hold exactly the constants the folded program has.
//! A param or literal is *structural* when a builtin needs its value at
//! compile time: [`Lowerer::konst`] is the one place that decides it, and
//! [`lower_uniform`] finds them all by lowering until no new one turns up.
//! A literal is known by its span; the defaults the checker fills in, `pi`
//! and `true` are [`TKind::Number`]s, always compiled in. Past
//! [`MAX_UNIFORMS`] slots, further values are compiled in.
//!
//! **Passes** (docs/design/passes.md). A `pass` item is lowered once,
//! the first time something reads it: its value is lowered with `uv` bound to
//! the pass's own texel centres (the builder's coordinate registers, as in
//! every stage) and `texel` to its grid, then registered with
//! [`Builder::eval_pass`]. Each read is a [`Builder::read`] at the current
//! coordinate from the current stage's grid: a `Load` when aligned (an `auto`
//! pass read at `uv` by the outputs), else a bilinear `Sample`, so `.at(q)`
//! samples a pass at `q`. The result is a [`Staged`] program; a graph
//! without passes is one stage, exactly the [`Program`] it always was.
//!
//! **Multi-pass builtins** (docs/design/passes.md, [`Lowerer::multipass`]). `blur`,
//! `distance_transform` and the erosion builtins lower their field argument
//! as a pass on the operator's grid (the bake size, 512² for erosion, or the
//! `res` of the `pass` item whose whole value the call is), add the
//! operator's kernel passes over it (one or more per erosion step), and read
//! the result at the current coordinate like any pass. Their scalar
//! arguments are constants or uniform slots ([`Kernel`]).

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};

use isoline_core::erosion::MAX_STEPS;
use isoline_core::kernel::{EDT_FAR, MAX_BLUR_PX};
use isoline_core::{
    Addr, Axis, BinOp, BlurKind, Builder, HydraulicStage, Kernel, Op, Output, PassId, Reg, Res,
    Staged, TernOp, ThermalStage, Type, UnOp,
};

use crate::ast::BinaryOp;
use crate::builtins::{Kind, Param};
use crate::check::{Checked, CheckedImage, CheckedPass, TArg, TCall, TExpr, TKind, param_refs};
use crate::diag::{Diagnostic, Span};

/// How params and literals lower; see the module docs.
#[derive(Clone, Copy, Debug)]
pub enum Mode<'s> {
    /// Every param and literal is folded into the ops.
    Folded,
    /// The params and literals not in [`Structural`] are uniform slots.
    Uniform(&'s Structural),
}

/// The values a builtin needs at compile time ([`Lowerer::konst`]), which
/// stay compiled into the GPU's program.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Structural {
    /// Per param (by index).
    pub params: Vec<bool>,
    /// Literals ([`TKind::Literal`]), by span.
    pub literals: BTreeSet<Span>,
}

/// What [`Lowerer::konst`] found structural in one lowering.
#[derive(Clone, Debug, Default)]
pub struct Consumed {
    pub params: BTreeSet<usize>,
    pub literals: BTreeSet<Span>,
}

/// The most uniform slots a program has: the `vec4`s after the 32-byte head
/// of the uniform block fill 16 KiB, the smallest uniform binding wgpu's
/// downlevel limits allow. Past it, a param or literal is compiled in (so
/// editing it recompiles); few graphs come close.
pub const MAX_UNIFORMS: usize = (16384 - 32) / 4;

/// The compile-time value of a builtin argument that only *may* be constant
/// ([`Lowerer::konst_opt`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Konst {
    /// A constant.
    Const(f64),
    /// Constant now, but a uniform param: lower it for any value.
    Uniform,
    /// Varies over the texture.
    Dynamic,
}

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

/// A lowered `pass` item: a pass, or its value when that does not vary over
/// the grid (then there is nothing to store).
#[derive(Clone, Copy, Debug)]
enum PassRef {
    Pass(PassId, u8),
    Value(V),
}

/// What a value lowered in one stage depends on besides its coordinate: the
/// stage's grid (for aligned reads) and its `texel`.
type StageKey = (Res, u32, u32);

pub struct Lowerer<'a> {
    pub b: Builder,
    coord: (Reg, Reg),
    memo: HashMap<(usize, Reg, Reg, StageKey), V>,
    lets: &'a [TExpr],
    let_names: &'a [String],
    passes: &'a [CheckedPass],
    images: &'a [CheckedImage],
    pass_memo: HashMap<usize, PassRef>,
    /// The grid of the stage being lowered: `Auto` for the outputs.
    stage: Res,
    /// `texel` at the bake size.
    bake_texel: (f32, f32),
    /// The bake size (the grid of `auto` passes).
    size: (u32, u32),
    pub tile: bool,
    graph_seed: i64,
    cli_seed: i64,
    pub texel: (f32, f32),
    pub diags: Vec<Diagnostic>,
    seen: HashSet<(&'static str, Span)>,
    /// `Some(structural)` in [`Mode::Uniform`].
    structural: Option<&'a Structural>,
    /// Uniform slots by the structure of the expression they hold.
    slots: HashMap<String, Reg>,
    /// Params and literals whose value a builtin needed at compile time.
    consumed: RefCell<Consumed>,
    /// The params each let uses ([`param_refs`]).
    let_params: RefCell<HashMap<usize, Vec<usize>>>,
    /// The literals each let uses ([`literal_refs`]).
    let_literals: RefCell<HashMap<usize, Vec<Span>>>,
}

/// Lower a checked graph to an optimised staged program.
pub fn lower(
    checked: &Checked,
    width: u32,
    height: u32,
    cli_seed: i64,
) -> (Staged, Vec<Diagnostic>) {
    let (p, diags, _) = lower_mode(checked, width, height, cli_seed, Mode::Folded);
    (p, diags)
}

/// Lower a checked graph with params and literals as `mode` says. Also
/// returns the ones a builtin needed at compile time.
pub fn lower_mode(
    checked: &Checked,
    width: u32,
    height: u32,
    cli_seed: i64,
    mode: Mode,
) -> (Staged, Vec<Diagnostic>, Consumed) {
    let mut lw = Lowerer::new(checked, width, height, cli_seed, mode);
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
    let Lowerer {
        b, diags, consumed, ..
    } = lw;
    (b.finish_staged(outputs), diags, consumed.into_inner())
}

/// Values to lower as a second program, by name: block outputs, lets, params
/// or outs of the checked tree, with its size ([`lower_lets`]).
pub type ExtraLets<'l> = (&'l [(String, TExpr)], u32, u32);

/// The GPU's program ([`lower_uniform`]): its stages, the extra program,
/// and what stays compiled in.
pub struct Uniform {
    pub main: Staged,
    pub extra: Option<Staged>,
    /// Per param: does its value shape the program (docs/design/compiler.md)?
    pub structural_params: Vec<bool>,
    /// The literals compiled in, by span: the ones a builtin needs at
    /// compile time. Every other literal is a uniform slot.
    pub structural_literals: BTreeSet<Span>,
}

/// Lower with every non-structural param and literal as a uniform slot (the
/// GPU's program), and the lets in `extra` the same way (as [`lower_lets`]).
/// Returns the main program, the extra one (when `extra` is given) and what
/// is structural (docs/design/compiler.md).
pub fn lower_uniform(
    checked: &Checked,
    width: u32,
    height: u32,
    cli_seed: i64,
    extra: Option<ExtraLets>,
) -> Uniform {
    let n = checked.params.len();
    // Lowering needs the value of the params and literals in `structural`;
    // lower again until it asks for no other (each round adds one at least,
    // so this ends).
    let mut structural = Structural {
        params: vec![false; n],
        literals: BTreeSet::new(),
    };
    let (main, extra) = loop {
        let mode = Mode::Uniform(&structural);
        let (main, _, mut used) = lower_mode(checked, width, height, cli_seed, mode);
        let extra = extra.map(|(lets, w, h)| {
            let (p, more) = lower_lets_mode(checked, lets, w, h, cli_seed, mode);
            used.params.extend(more.params);
            used.literals.extend(more.literals);
            p
        });
        let new: Vec<usize> = (used.params.iter().copied())
            .filter(|&i| !structural.params[i])
            .collect();
        let lits: Vec<Span> = (used.literals.iter().copied())
            .filter(|s| !structural.literals.contains(s))
            .collect();
        if new.is_empty() && lits.is_empty() {
            break (main, extra);
        }
        for i in new {
            structural.params[i] = true;
        }
        structural.literals.extend(lits);
    };
    // For the editor's flag: a setting's params, and the params a structural
    // param's value is computed from, shape the program too.
    let mut flags = structural.params;
    for &i in &checked.setting_params {
        flags[i] = true;
    }
    loop {
        let mut changed = false;
        for i in 0..n {
            if flags[i] {
                for &d in &checked.param_deps[i] {
                    changed |= !std::mem::replace(&mut flags[d], true);
                }
            }
        }
        if !changed {
            break;
        }
    }
    Uniform {
        main,
        extra,
        structural_params: flags,
        structural_literals: structural.literals,
    }
}

/// Lower some values of the checked tree (block outputs, lets, params or
/// outs, as expressions of it) as the outputs of a separate program, each
/// named by its pair's string; used for the editor's node thumbnails (#14,
/// #86). The main program from [`lower`] is
/// untouched: this is a second, independent lowering of the same tree.
/// The result is staged with the passes its values read (image inputs and
/// computed passes alike, #79): `auto` passes on its own grid
/// (`width × height`), fixed ones on theirs, so the editor's pass cache
/// gives a thumbnail the fixed-grid passes the preview already ran
/// (docs/design/passes.md).
pub fn lower_lets(
    checked: &Checked,
    lets: &[(String, TExpr)],
    width: u32,
    height: u32,
    cli_seed: i64,
) -> Staged {
    lower_lets_mode(checked, lets, width, height, cli_seed, Mode::Folded).0
}

fn lower_lets_mode(
    checked: &Checked,
    lets: &[(String, TExpr)],
    width: u32,
    height: u32,
    cli_seed: i64,
    mode: Mode,
) -> (Staged, Consumed) {
    let mut lw = Lowerer::new(checked, width, height, cli_seed, mode);
    let mut outputs = Vec::new();
    for (name, e) in lets {
        // A let outside the table (a stale index) is skipped.
        if matches!(e.kind, TKind::Let(i) if i >= checked.lets.len()) {
            continue;
        }
        let ty = if e.ty == Type::Int { Type::Float } else { e.ty };
        let val = lw.expr(e);
        let val = lw.convert(val, ty.components());
        outputs.push(Output {
            name: name.clone(),
            ty,
            regs: val.regs().to_vec(),
        });
    }
    let consumed = lw.consumed.take();
    (lw.b.finish_staged(outputs), consumed)
}

impl<'a> Lowerer<'a> {
    fn new(
        checked: &'a Checked,
        width: u32,
        height: u32,
        cli_seed: i64,
        mode: Mode<'a>,
    ) -> Lowerer<'a> {
        let mut b = Builder::new();
        let u = b.coord_u();
        let v = b.coord_v();
        let texel = (1.0 / width.max(1) as f32, 1.0 / height.max(1) as f32);
        Lowerer {
            b,
            coord: (u, v),
            memo: HashMap::new(),
            lets: &checked.lets,
            let_names: &checked.let_names,
            passes: &checked.passes,
            images: &checked.images,
            pass_memo: HashMap::new(),
            stage: Res::Auto,
            bake_texel: texel,
            size: (width, height),
            tile: checked.tile,
            graph_seed: checked.seed,
            cli_seed,
            texel,
            diags: Vec::new(),
            seen: HashSet::new(),
            structural: match mode {
                Mode::Folded => None,
                Mode::Uniform(s) => Some(s),
            },
            slots: HashMap::new(),
            consumed: RefCell::new(Consumed::default()),
            let_params: RefCell::new(HashMap::new()),
            let_literals: RefCell::new(HashMap::new()),
        }
    }

    /// The params `e` uses.
    fn params_of(&self, e: &TExpr) -> BTreeSet<usize> {
        let mut out = BTreeSet::new();
        param_refs(e, self.lets, &mut self.let_params.borrow_mut(), &mut out);
        out
    }

    /// The literals `e` uses.
    fn literals_of(&self, e: &TExpr) -> BTreeSet<Span> {
        let mut out = BTreeSet::new();
        literal_refs(e, self.lets, &mut self.let_literals.borrow_mut(), &mut out);
        out
    }

    /// Does `e` use a param or literal that is a uniform slot (never in
    /// folded mode)?
    fn uses_uniform(&self, e: &TExpr) -> bool {
        match self.structural {
            None => false,
            Some(s) => {
                self.params_of(e).iter().any(|&i| !s.params[i])
                    || (self.literals_of(e).iter()).any(|l| !s.literals.contains(l))
            }
        }
    }

    /// A colour written in the source (a colour literal, `hex`'s text) at
    /// `span`: uniform slots in [`Mode::Uniform`] (no builtin needs a colour
    /// at compile time), else constants. An opaque colour's alpha stays a
    /// constant 1, so a gradient of opaque stops is still exactly opaque
    /// (`mix(1, 1, t)` folds) and editing a colour's RGB keeps the pipeline.
    pub fn color(&mut self, rgba: [f32; 4], span: Span) -> V {
        let mut r = [0; 4];
        for (i, &x) in rgba.iter().enumerate() {
            r[i] = if self.structural.is_some() && !(i == 3 && x == 1.0) {
                self.slot(format!("c{}:{}.{i}", span.start, span.end), x)
            } else {
                self.c(x)
            };
        }
        V::from_slice(&r)
    }

    /// A key naming what a constant scalar expression computes, by its
    /// structure (not its value), so equal expressions share a slot.
    fn slot_key(e: &TExpr, out: &mut String) {
        use std::fmt::Write as _;
        match &e.kind {
            TKind::Number(x) => {
                let _ = write!(out, "{:x}", x.to_bits());
            }
            // A literal by where it is, not its value, so a new value keeps
            // the slots.
            TKind::Literal(_) => {
                let _ = write!(out, "s{}:{}", e.span.start, e.span.end);
            }
            TKind::Param { index, .. } => {
                let _ = write!(out, "p{index}");
            }
            TKind::Let(i) => {
                let _ = write!(out, "l{i}");
            }
            TKind::Cast(a) => Self::slot_key(a, out),
            TKind::Swizzle(a, c) => {
                Self::slot_key(a, out);
                let _ = write!(out, ".{c:?}");
            }
            TKind::Neg(a) => {
                out.push_str("(-");
                Self::slot_key(a, out);
                out.push(')');
            }
            TKind::Arith(op, a, b) => {
                let _ = write!(out, "({op:?} ");
                Self::slot_key(a, out);
                out.push(' ');
                Self::slot_key(b, out);
                out.push(')');
            }
            // Never constant (the checker gives them no value).
            _ => {
                let _ = write!(out, "?{:?}", e.span);
            }
        }
    }

    /// The slot holding `value` under `key`; a constant once the program
    /// has [`MAX_UNIFORMS`] slots.
    fn slot(&mut self, key: String, value: f32) -> Reg {
        if let Some(&r) = self.slots.get(&key) {
            return r;
        }
        if self.b.uniform_count() >= MAX_UNIFORMS {
            return self.c(value);
        }
        let r = self.b.param(value);
        self.slots.insert(key, r);
        r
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
            if self.uses_uniform(e) {
                let mut key = String::new();
                Self::slot_key(e, &mut key);
                return V::scalar(self.slot(key, k as f32));
            }
            return V::scalar(self.c(k as f32));
        }
        match &e.kind {
            // A literal always has a value, so the branch above lowers it.
            TKind::Number(x) | TKind::Literal(x) => V::scalar(self.c(*x as f32)),
            TKind::Color(c) => self.color(*c, e.span),
            TKind::Param { index, value } => {
                let uniform = self.structural.is_some_and(|s| !s.params[*index]);
                let r: Vec<Reg> = value
                    .iter()
                    .enumerate()
                    .map(|(c, &x)| {
                        if uniform {
                            self.slot(format!("p{index}.{c}"), x as f32)
                        } else {
                            self.c(x as f32)
                        }
                    })
                    .collect();
                V::from_slice(&r)
            }
            TKind::Uv => V::from_slice(&[self.coord.0, self.coord.1]),
            TKind::Texel => {
                let (x, y) = self.texel;
                let r = [self.c(x), self.c(y)];
                V::from_slice(&r)
            }
            TKind::Let(i) => {
                let stage = (self.stage, self.texel.0.to_bits(), self.texel.1.to_bits());
                let key = (*i, self.coord.0, self.coord.1, stage);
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
            TKind::Pass(i) => match self.pass(*i) {
                PassRef::Value(v) => v,
                PassRef::Pass(p, n) => {
                    let (u, v) = self.coord;
                    let r: Vec<Reg> = (0..n)
                        .map(|c| self.b.read(p, c, u, v, self.stage))
                        .collect();
                    V::from_slice(&r)
                }
            },
            TKind::Error => V::scalar(self.c(0.0)),
        }
    }

    /// Lower pass `i` (into [`Checked::passes`]) on first use.
    fn pass(&mut self, i: usize) -> PassRef {
        if let Some(&p) = self.pass_memo.get(&i) {
            return p;
        }
        let passes = self.passes;
        let cp = &passes[i];
        // A multi-pass builtin that is the whole value runs on the item's
        // grid, and its result is the pass (docs/design/passes.md).
        if let TKind::Call(call) = &cp.value.kind
            && is_multipass(call.builtin.name)
            && operator_channels(call) == cp.ty.components()
        {
            let p = self.operator(call, Some((cp.res, cp.addr, &cp.name)));
            if let PassRef::Value(_) = p {
                self.warn(
                    "W0009",
                    cp.value.span,
                    format!("pass `{}` is constant", cp.name),
                    "this does not depend on `uv`".into(),
                );
            }
            self.pass_memo.insert(i, p);
            return p;
        }
        let saved = (self.coord, self.stage, self.texel);
        self.coord = (self.b.coord_u(), self.b.coord_v());
        self.stage = cp.res;
        self.texel = cp.res.texel(self.bake_texel);
        let v = self.expr(&cp.value);
        let v = self.convert(v, cp.ty.components());
        (self.coord, self.stage, self.texel) = saved;
        let p = if self.varies(v.regs()) {
            let id = self
                .b
                .eval_pass(&cp.name, cp.ty, v.regs().to_vec(), cp.res, cp.addr);
            PassRef::Pass(id, v.n)
        } else {
            self.warn(
                "W0009",
                cp.value.span,
                format!("pass `{}` is constant", cp.name),
                "this does not depend on `uv`".into(),
            );
            PassRef::Value(v)
        };
        self.pass_memo.insert(i, p);
        p
    }

    /// Lower a call of a multi-pass builtin (`blur`, `distance_transform`,
    /// docs/design/passes.md) outside a `pass` item: its passes at the bake size, read at the
    /// current coordinate.
    pub fn multipass(&mut self, call: &TCall) -> V {
        match self.operator(call, None) {
            PassRef::Value(v) => v,
            PassRef::Pass(p, n) => {
                let (u, v) = self.coord;
                let r: Vec<Reg> = (0..n)
                    .map(|c| self.b.read(p, c, u, v, self.stage))
                    .collect();
                V::from_slice(&r)
            }
        }
    }

    /// The passes of a multi-pass builtin on `grid` (`res`, `addr` and the
    /// name of the `pass` item), or on the bake size with the graph's
    /// addressing. Its field input is lowered on that grid, with `uv` and
    /// `texel` bound to it. A constant input gives a constant.
    fn operator(&mut self, call: &TCall, grid: Option<(Res, Addr, &str)>) -> PassRef {
        let default_addr = if self.tile { Addr::Wrap } else { Addr::Clamp };
        let erosion = is_erosion(call.builtin.name);
        // Erosion depends on its grid, so it does not follow the bake size
        // (docs/design/passes.md).
        let default_res = if erosion {
            Res::Fixed(EROSION_RES)
        } else {
            Res::Auto
        };
        let (res, addr, name) = grid.unwrap_or((default_res, default_addr, call.builtin.name));
        let n = operator_channels(call);
        let saved = (self.coord, self.stage, self.texel);
        self.coord = (self.b.coord_u(), self.b.coord_v());
        self.stage = res;
        self.texel = res.texel(self.bake_texel);
        let input = self.arg(call, 0);
        let input = self.convert(input, n);
        (self.coord, self.stage, self.texel) = saved;
        if erosion {
            return self.erosion(call, input, (res, addr, name), grid.is_some());
        }
        let edt = call.builtin.name == "distance_transform";
        if !self.varies(input.regs()) {
            if !edt {
                // The weights sum to one: a blurred constant is the constant.
                return PassRef::Value(input);
            }
            // No edge anywhere: every texel is far inside or far outside.
            let threshold = self.argf(call, 1);
            let inside = self.bin(BinOp::Step, threshold, input.x());
            let (near, far) = (self.c(-EDT_FAR), self.c(EDT_FAR));
            return PassRef::Value(V::scalar(self.tern(TernOp::Select, inside, near, far)));
        }
        let src = self.input_pass(&format!("{name}.in"), input, res, addr);
        if edt {
            let threshold = self.argf(call, 1);
            let cols = self.b.kernel_pass(
                &format!("{name}.columns"),
                Type::Float,
                Kernel::EdtColumns { src, threshold },
            );
            let rows = self
                .b
                .kernel_pass(name, Type::Sdf, Kernel::EdtRows { src: cols });
            return PassRef::Pass(rows, 1);
        }
        let radius = self.argf(call, 1);
        self.check_blur_radius(call, res, name);
        let kind = match self.enum_arg(call, 2) {
            "box" => BlurKind::Box,
            _ => BlurKind::Gaussian,
        };
        let ty = Type::vec(n);
        let blur = |src, axis| Kernel::Blur {
            src,
            axis,
            kind,
            radius,
        };
        let x = self
            .b
            .kernel_pass(&format!("{name}.x"), ty, blur(src, Axis::X));
        let y = self.b.kernel_pass(name, ty, blur(x, Axis::Y));
        PassRef::Pass(y, n as u8)
    }

    /// The passes of an erosion builtin (docs/design/passes.md) over `input`, already lowered
    /// on `grid`: one pass per thermal half-step, three per hydraulic step.
    /// As the whole value of a `pass` item (`item`), the result is a
    /// one-channel pass named after the item; otherwise it is the value read
    /// at the current coordinate. `erode_hydraulic`, `erosion_flow` and
    /// `erosion_deposit` with the same arguments build the same passes, so
    /// hash-consing shares one simulation between them.
    fn erosion(&mut self, call: &TCall, input: V, grid: (Res, Addr, &str), item: bool) -> PassRef {
        let (res, addr, name) = grid;
        let which = call.builtin.name;
        if !self.varies(input.regs()) {
            // A flat height stays flat: nothing slides, water stands still.
            return PassRef::Value(match which {
                "erode_thermal" | "erode_hydraulic" => input,
                _ => V::scalar(self.c(0.0)),
            });
        }
        let steps = self.erosion_steps(call, name);
        self.check_erosion_args(call, name);
        if which == "erode_thermal" {
            let args = [self.argf(call, 2), self.argf(call, 3), self.argf(call, 4)];
            let mut h = self.input_pass(&format!("{name}.in"), input, res, addr);
            for i in 0..steps {
                let o = self.b.kernel_pass(
                    &format!("{name}.{i}.outflow"),
                    Type::Vec2,
                    Kernel::Thermal {
                        src: h,
                        stage: ThermalStage::Outflow,
                        args,
                    },
                );
                let n = if i + 1 == steps {
                    name.to_string()
                } else {
                    format!("{name}.{i}")
                };
                h = self.b.kernel_pass(
                    &n,
                    Type::Float,
                    Kernel::Thermal {
                        src: o,
                        stage: ThermalStage::Apply,
                        args,
                    },
                );
            }
            return PassRef::Pass(h, 1);
        }
        // One name for the three siblings' shared passes.
        let base = if item { name } else { "erode_hydraulic" };
        let seed = self.konst(call, 8).unwrap_or(0.0) as i64;
        let args = [
            self.argf(call, 2),
            self.argf(call, 3),
            self.argf(call, 4),
            self.argf(call, 5),
            self.argf(call, 6),
            self.argf(call, 7),
            self.seed(seed),
        ];
        // The state (terrain, water, sediment, accumulated outflow).
        let zero = self.c(0.0);
        let start = self.b.eval_pass(
            &format!("{base}.in"),
            Type::Vec4,
            vec![input.x(), zero, zero, zero],
            res,
            addr,
        );
        let mut state = start;
        let mut flux = None;
        for i in 0..steps {
            let kernel = |stage, state, flux| Kernel::Hydraulic {
                stage,
                state,
                flux,
                step: i,
                args,
            };
            let f = self.b.kernel_pass(
                &format!("{base}.{i}.flux"),
                Type::Vec4,
                kernel(HydraulicStage::Flux, state, flux),
            );
            let e = self.b.kernel_pass(
                &format!("{base}.{i}.erode"),
                Type::Vec4,
                kernel(HydraulicStage::Erode, state, Some(f)),
            );
            let n = if i + 1 == steps {
                format!("{base}.state")
            } else {
                format!("{base}.{i}")
            };
            state = self
                .b
                .kernel_pass(&n, Type::Vec4, kernel(HydraulicStage::Advect, e, Some(f)));
            flux = Some(f);
        }
        let value = |lw: &mut Self, u: Reg, v: Reg, stage: Res| match which {
            "erosion_flow" => {
                // Net flux accumulated over the steps, over the rain that
                // fell on one texel: about the texels draining through it.
                let acc = lw.b.read(state, 3, u, v, stage);
                let total = lw.mulc(args[0], steps as f32);
                let tiny = lw.c(1e-12);
                let total = lw.max(total, tiny);
                lw.div(acc, total)
            }
            "erosion_deposit" => {
                let end = lw.b.read(state, 0, u, v, stage);
                let start = lw.b.read(start, 0, u, v, stage);
                lw.sub(end, start)
            }
            _ => lw.b.read(state, 0, u, v, stage),
        };
        if item {
            // The item's own one-channel pass, read aligned from the state.
            let (u, v) = (self.b.coord_u(), self.b.coord_v());
            let r = value(self, u, v, res);
            let p = self.b.eval_pass(name, Type::Float, vec![r], res, addr);
            return PassRef::Pass(p, 1);
        }
        let (u, v) = self.coord;
        let stage = self.stage;
        PassRef::Value(V::scalar(value(self, u, v, stage)))
    }

    /// The `steps` of an erosion builtin, in `1..=MAX_STEPS` (E0313 outside,
    /// then clamped so lowering can go on).
    fn erosion_steps(&mut self, call: &TCall, name: &str) -> u32 {
        let steps = self.konst(call, 1).unwrap_or(1.0);
        let max = MAX_STEPS as f64;
        if !(1.0..=max).contains(&steps) {
            let span = self.arg_expr(call, 1).span;
            self.range_error(
                span,
                call,
                name,
                "steps",
                steps,
                format!("not in 1..={MAX_STEPS}"),
                "a step moves material about one texel; for a stronger effect on the same \
                 grid use more steps or a larger rate",
            );
        }
        steps.clamp(1.0, max) as u32
    }

    /// E0313 for an erosion argument out of its range (a uniform one at its
    /// current value; the kernels clamp it at bake time).
    fn check_erosion_args(&mut self, call: &TCall, name: &str) {
        // (argument, lowest, highest, whether the lowest is excluded)
        let ranges: &[(&str, f64, f64, bool)] = &[
            ("talus", 0.0, f64::INFINITY, false),
            ("rate", 0.0, 1.0, false),
            ("rain", 0.0, f64::INFINITY, false),
            ("capacity", 0.0, f64::INFINITY, false),
            ("dissolve", 0.0, 1.0, false),
            ("deposit", 0.0, 1.0, false),
            ("evaporate", 0.0, 1.0, false),
            ("scale", 0.0, f64::INFINITY, true),
        ];
        for (i, param) in call.builtin.params.iter().enumerate() {
            let Some(&(arg, lo, hi, open)) = ranges.iter().find(|r| r.0 == param.name) else {
                continue;
            };
            let e = self.arg_expr(call, i);
            let Some(x) = e.konst else {
                continue;
            };
            let ok = if open { x > lo } else { x >= lo } && x <= hi;
            if ok {
                continue;
            }
            let range = match (hi.is_finite(), open) {
                (true, _) => format!("not in {lo}..={hi}"),
                (false, true) => format!("must be more than {lo}"),
                (false, false) => format!("must be at least {lo}"),
            };
            let note = if arg == "scale" {
                "`scale` is the height in uv that 1.0 stands for, such as 0.1"
            } else {
                "out-of-range values would make the simulation unstable"
            };
            self.range_error(e.span, call, name, arg, x, range, note);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn range_error(
        &mut self,
        span: Span,
        call: &TCall,
        name: &str,
        arg: &str,
        value: f64,
        label: String,
        note: &str,
    ) {
        if !self.seen.insert(("E0313", span)) {
            return;
        }
        let of = if name == call.builtin.name {
            format!("`{name}`")
        } else {
            format!("`{}` (pass `{name}`)", call.builtin.name)
        };
        self.diags.push(
            Diagnostic::error(
                "E0313",
                format!("`{arg}` = {value} is out of range for {of}"),
            )
            .at(span, label)
            .note(note),
        );
    }

    /// The pass holding `input` on the grid `res` with `addr`: an existing
    /// pass when `input` is exactly an aligned read of all of one (a blur of
    /// a pass item on its own grid), else a new pointwise pass.
    fn input_pass(&mut self, name: &str, input: V, res: Res, addr: Addr) -> PassId {
        let regs = input.regs();
        if let Op::Load { pass, .. } = self.b.op(regs[0])
            && self.b.pass_res(pass) == res
            && self.b.pass_addr(pass) == addr
            && self.b.pass_channels(pass) == regs.len()
            && regs.iter().enumerate().all(|(c, &r)| {
                self.b.op(r)
                    == Op::Load {
                        pass,
                        chan: c as u8,
                    }
            })
        {
            return pass;
        }
        let ty = Type::vec(regs.len());
        self.b.eval_pass(name, ty, regs.to_vec(), res, addr)
    }

    /// E0312 when a blur's radius is more than [`MAX_BLUR_PX`] texels of its
    /// grid (docs/design/passes.md). The radius is a constant here (a uniform
    /// one at its current value); the kernels clamp it at bake time.
    fn check_blur_radius(&mut self, call: &TCall, res: Res, name: &str) {
        let e = self.arg_expr(call, 1);
        let Some(radius) = e.konst else {
            return;
        };
        let (w, h) = res.size(self.size.0, self.size.1);
        let px = radius * w.max(h) as f64;
        if px <= MAX_BLUR_PX as f64 || !self.seen.insert(("E0312", e.span)) {
            return;
        }
        let grid = match res {
            Res::Auto => format!("the bake size ({w}×{h})"),
            r => format!("{r}"),
        };
        self.diags.push(
            Diagnostic::error(
                "E0312",
                format!("the blur radius of `{name}` is {px:.0} texels; the limit is 512"),
            )
            .at(e.span, format!("{radius} uv at {grid}"))
            .note(
                "use a smaller radius, or blur in a `pass` item with a lower `res` \
                 (`pass soft = blur(h, r) with res=256`)",
            ),
        );
    }

    /// Does any of `regs` depend on a register matching `hit`?
    fn depends(&self, regs: &[Reg], hit: impl Fn(&Op) -> bool) -> bool {
        let mut seen = HashSet::new();
        let mut stack: Vec<Reg> = regs.to_vec();
        while let Some(r) = stack.pop() {
            if !seen.insert(r) {
                continue;
            }
            let op = self.b.op(r);
            if hit(&op) {
                return true;
            }
            op.for_each_operand(|a| stack.push(a));
        }
        false
    }

    /// Does a value vary over the grid (read `uv` or a pass)?
    fn varies(&self, regs: &[Reg]) -> bool {
        self.depends(regs, |op| {
            matches!(op, Op::CoordU | Op::CoordV) || op.pass().is_some()
        })
    }

    /// Lower a call of `image()` (docs/design/compiler.md): register the image
    /// as a pass with its addressing and read its four channels at `p`.
    pub fn image(&mut self, call: &TCall) -> V {
        let TArg::Image(i) = call.args[0] else {
            panic!("the path of `image` was not resolved");
        };
        let p = self.arg(call, 1);
        let addr = match self.enum_arg(call, 3) {
            "wrap" => Addr::Wrap,
            "clamp" => Addr::Clamp,
            _ if self.tile => Addr::Wrap,
            _ => Addr::Clamp,
        };
        let Some(data) = self.images[i].data.clone() else {
            // Not read: only when checking without images, which reports
            // nothing to bake; keep lowering total.
            let z = self.c(0.0);
            return V::from_slice(&[z; 4]);
        };
        let id = self.b.image_pass(&data, addr);
        let regs: Vec<Reg> = (0..4)
            .map(|c| self.b.read(id, c, p.x(), p.y(), self.stage))
            .collect();
        V::from_slice(&regs)
    }

    /// The step for finite differences of the field `e`: `texel`, but at
    /// least one texel of every pass that `e` reads (docs/design/passes.md), so differencing a bilinear pass does not show its grid. For
    /// a field without passes this is `texel`.
    pub fn fd_step(&self, e: &TExpr) -> (f32, f32) {
        let mut step = self.texel;
        let mut seen = HashSet::new();
        self.pass_texels(e, &mut seen, &mut step);
        step
    }

    fn pass_texels(&self, e: &TExpr, seen: &mut HashSet<usize>, step: &mut (f32, f32)) {
        match &e.kind {
            TKind::Pass(i) => {
                let t = self.passes[*i].res.texel(self.bake_texel);
                *step = (step.0.max(t.0), step.1.max(t.1));
            }
            TKind::Let(i) => {
                if seen.insert(*i)
                    && let Some(l) = self.lets.get(*i)
                {
                    self.pass_texels(l, seen, step);
                }
            }
            TKind::Cast(a) | TKind::Neg(a) | TKind::Swizzle(a, _) => {
                self.pass_texels(a, seen, step)
            }
            TKind::Arith(_, a, b) => {
                self.pass_texels(a, seen, step);
                self.pass_texels(b, seen, step);
            }
            TKind::Call(c) => {
                for a in &c.args {
                    match a {
                        TArg::Expr(x) => self.pass_texels(x, seen, step),
                        TArg::Stops(s) => {
                            for (t, v) in s {
                                self.pass_texels(t, seen, step);
                                self.pass_texels(v, seen, step);
                            }
                        }
                        TArg::Image(i) => {
                            // An image is bilinear too: step at least one
                            // of its texels.
                            if let Some(d) = &self.images[*i].data {
                                let t = (1.0 / d.width as f32, 1.0 / d.height as f32);
                                *step = (step.0.max(t.0), step.1.max(t.1));
                            }
                        }
                        TArg::Enum(..) | TArg::Path(..) | TArg::Hex(..) => {}
                    }
                }
            }
            TKind::Number(_)
            | TKind::Literal(_)
            | TKind::Color(_)
            | TKind::Param { .. }
            | TKind::Uv
            | TKind::Texel
            | TKind::Error => {}
        }
    }

    /// The input `i` of a multi-tap builtin (`normal_from_height`,
    /// `curvature`, `ao_from_height`) that reads it at `n` offsets of the
    /// current coordinate (docs/design/passes.md, "Multi-tap builtins").
    ///
    /// Inlining evaluates the input once per tap. When its estimated cost
    /// ([`Self::tap_cost`]) times `n` is over [`TAP_BUDGET`], the input is
    /// materialised instead: lowered once on the current stage's grid as a
    /// pass, which every tap samples. Only at the stage's own `uv`: under
    /// `at`, `warp`, `scatter` or `wrap` the taps may lie anywhere, where a
    /// pass would clamp, so the input stays inline and W0010 suggests a
    /// `pass` item (which the user then opts into, clamping included).
    pub fn taps<'e>(&mut self, call: &'e TCall, i: usize, n: usize) -> Taps<'e> {
        let e = self.arg_expr(call, i);
        let cost = self.tap_cost(e) * n as f64;
        if cost <= TAP_BUDGET {
            return Taps::Inline(e);
        }
        let uv = (self.b.coord_u(), self.b.coord_v());
        if self.coord != uv {
            if self.seen.insert(("W0010", call.span)) {
                let name = call.builtin.name;
                self.diags.push(
                    Diagnostic::warning("W0010", format!("`{name}` evaluates its input {n} times"))
                        .at(
                            e.span,
                            format!("inlined {n} times (estimated cost {cost:.0})"),
                        )
                        .note(format!(
                            "`{name}` is evaluated at a moved coordinate (inside `at`, `warp`, \
                         `scatter` or `wrap`), so its input cannot become a pass automatically \
                         and the shader may take seconds to compile on the GPU; make the input a \
                         `pass` item (`pass h = …`), which `{name}` then samples",
                        )),
                );
            }
            return Taps::Inline(e);
        }
        let v = self.expr(e).x();
        if !self.varies(&[v]) {
            return Taps::Inline(e);
        }
        let name = match &e.kind {
            TKind::Let(l) => self.let_names.get(*l).cloned(),
            _ => None,
        }
        .unwrap_or_else(|| format!("{}.in", call.builtin.name));
        let addr = if self.tile { Addr::Wrap } else { Addr::Clamp };
        let p = self.input_pass(&name, V::scalar(v), self.stage, addr);
        Taps::Pass(p)
    }

    /// The input of a multi-tap builtin ([`Self::taps`]) at the current
    /// coordinate plus `(du, dv)`. A zero offset is the coordinate itself,
    /// so the centre tap is the value already lowered there (and an aligned
    /// read of a materialised input).
    pub fn tap(&mut self, t: &Taps, du: f32, dv: f32) -> Reg {
        let (u, v) = self.coord;
        let (u, v) = if du == 0.0 && dv == 0.0 {
            (u, v)
        } else {
            let (du, dv) = (self.c(du), self.c(dv));
            (self.add(u, du), self.add(v, dv))
        };
        match *t {
            Taps::Inline(e) => self.expr_at(e, u, v).x(),
            Taps::Pass(p) => self.b.read(p, 0, u, v, self.stage),
        }
    }

    /// A rough estimate of what lowering `e` once costs, in IR ops: 1 per
    /// arithmetic op and component, [`NOISE_COST`] per noise evaluation
    /// (three for a Worley one, one per octave of a fractal), 8 per other
    /// builtin call, 2 per pass read, with re-evaluations (`at`, `warp`,
    /// `scatter`, `wrap`, inlined taps) counted each time. It is computed
    /// from the typed tree, not the IR, so the CPU's folded program and the
    /// GPU's uniform one make the same choice in [`Self::taps`], whatever
    /// the params' values.
    pub fn tap_cost(&self, e: &TExpr) -> f64 {
        self.cost_in(e, &mut HashSet::new())
    }

    fn cost_in(&self, e: &TExpr, seen: &mut HashSet<usize>) -> f64 {
        if e.konst.is_some() && e.ty.is_scalar() {
            return 0.0;
        }
        let n = e.ty.components() as f64;
        match &e.kind {
            TKind::Let(i) => match self.lets.get(*i) {
                Some(l) if seen.insert(*i) => self.cost_in(l, seen),
                _ => 0.0,
            },
            TKind::Pass(_) => READ_COST * n,
            TKind::Cast(a) | TKind::Swizzle(a, _) => self.cost_in(a, seen),
            TKind::Neg(a) => n + self.cost_in(a, seen),
            TKind::Arith(_, a, b) => n + self.cost_in(a, seen) + self.cost_in(b, seen),
            TKind::Call(c) => self.call_cost(c, seen),
            TKind::Number(_)
            | TKind::Literal(_)
            | TKind::Color(_)
            | TKind::Param { .. }
            | TKind::Uv
            | TKind::Texel
            | TKind::Error => 0.0,
        }
    }

    fn call_cost(&self, c: &TCall, seen: &mut HashSet<usize>) -> f64 {
        use crate::builtins::Category;
        let expr = |i: usize| match c.args.get(i) {
            Some(TArg::Expr(e)) => Some(e),
            _ => None,
        };
        // The cost of the arguments from `from` on, evaluated once.
        let rest = |lw: &Self, from: usize, seen: &mut HashSet<usize>| -> f64 {
            c.args[from.min(c.args.len())..]
                .iter()
                .map(|a| match a {
                    TArg::Expr(e) => lw.cost_in(e, seen),
                    TArg::Stops(s) => s
                        .iter()
                        .map(|(t, v)| lw.cost_in(t, seen) + lw.cost_in(v, seen))
                        .sum(),
                    _ => 0.0,
                })
                .sum()
        };
        // A field argument evaluated `k` more times at other coordinates.
        let again = |lw: &Self, i: usize, k: f64| expr(i).map_or(0.0, |e| k * lw.tap_cost(e));
        let name = c.builtin.name;
        if let Some(n) = tap_count(name) {
            let h = expr(0).map_or(0.0, |e| self.tap_cost(e));
            let taps = if h * n as f64 > TAP_BUDGET {
                READ_COST * n as f64
            } else {
                h * n as f64
            };
            return CALL_COST + taps + rest(self, 1, seen);
        }
        let own = match name {
            "at" | "warp" => again(self, 0, 1.0),
            "wrap" => again(self, 0, 9.0),
            "scatter" => again(self, 0, 9.0),
            "value" | "perlin" | "simplex" | "rand" => NOISE_COST,
            "worley" | "worley_f2" | "worley_edge" => 3.0 * NOISE_COST,
            "curl" => 4.0 * NOISE_COST,
            "fbm" | "ridged" | "billow" => {
                let octaves = expr(2).and_then(|e| e.konst).unwrap_or(5.0).max(1.0);
                let basis = match c.args.get(5) {
                    Some(TArg::Enum("worley", _)) => 3.0,
                    _ => 1.0,
                };
                octaves * basis * NOISE_COST
            }
            "image" => READ_COST * 4.0,
            _ => CALL_COST,
        };
        // A multi-pass builtin's input goes into a pass of its own.
        if c.builtin.category == Category::Pass {
            return READ_COST;
        }
        let skip = usize::from(matches!(name, "at" | "warp" | "wrap" | "scatter"));
        own + rest(self, skip, seen)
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

    /// Compile-time value of argument `i`, if it folded. For a value the
    /// lowering *needs* (`octaves`, a seed, a tiling frequency): the params
    /// it comes from become structural. Use [`Self::konst_opt`] where a
    /// constant only allows a shortcut.
    pub fn konst(&self, call: &TCall, i: usize) -> Option<f64> {
        match &call.args[i] {
            TArg::Expr(e) => {
                if e.konst.is_some() && self.structural.is_some() {
                    let (params, literals) = (self.params_of(e), self.literals_of(e));
                    let mut c = self.consumed.borrow_mut();
                    c.params.extend(params);
                    c.literals.extend(literals);
                }
                e.konst
            }
            _ => None,
        }
    }

    /// Compile-time value of argument `i` where a constant only allows a
    /// shortcut (a hard edge for `soft = 0`): a uniform param is not
    /// structural, so the lowering must handle any value ([`Konst::Uniform`]).
    pub fn konst_opt(&self, call: &TCall, i: usize) -> Konst {
        match &call.args[i] {
            TArg::Expr(e) => match e.konst {
                Some(_) if self.uses_uniform(e) => Konst::Uniform,
                Some(k) => Konst::Const(k),
                None => Konst::Dynamic,
            },
            _ => Konst::Dynamic,
        }
    }

    /// For an argument that [`Self::konst_opt`] calls [`Konst::Uniform`]: a
    /// uniform slot holding its value times `scale`, rounded to `f32` as the
    /// folded program would (`None` otherwise).
    pub fn konst_slot(&mut self, call: &TCall, i: usize, scale: f64) -> Option<Reg> {
        let TArg::Expr(e) = &call.args[i] else {
            return None;
        };
        let k = e.konst?;
        if !self.uses_uniform(e) {
            return None;
        }
        let mut key = String::new();
        Self::slot_key(e, &mut key);
        if scale != 1.0 {
            key = format!("({key} * {:x})", scale.to_bits());
        }
        Some(self.slot(key, (k * scale) as f32))
    }

    pub fn enum_arg(&self, call: &TCall, i: usize) -> &'static str {
        match &call.args[i] {
            TArg::Enum(s, _) => s,
            _ => panic!("argument {i} of {} is not an enum", call.builtin.name),
        }
    }
}

/// How a multi-tap builtin reads its input ([`Lowerer::taps`]).
#[derive(Clone, Copy, Debug)]
pub enum Taps<'e> {
    /// Evaluated again at each tap.
    Inline(&'e TExpr),
    /// Materialised as this one-channel pass on the stage's grid, sampled
    /// at each tap.
    Pass(PassId),
}

/// The most a multi-tap builtin may inline: its input's estimated cost
/// ([`Lowerer::tap_cost`]) times its taps. Above it, the input becomes a
/// pass (docs/design/passes.md, "Multi-tap builtins"). For scale: the
/// `marble` example's height costs about 350, so its `normal_from_height` (4
/// taps) stays inline; the height of the graph in issue #137 costs about
/// 800, so both its normal and its ambient occlusion (17 taps) sample a
/// pass. The driver's compile time grows with the inlined code, and faster
/// than linearly: about 0.8 s for the first, 20 s for the second inlined.
pub const TAP_BUDGET: f64 = 2048.0;

/// [`Lowerer::tap_cost`] of one noise evaluation.
pub const NOISE_COST: f64 = 24.0;
const CALL_COST: f64 = 8.0;
const READ_COST: f64 = 2.0;

/// The taps of a multi-tap builtin that can materialise its input, or
/// `None` for another builtin.
pub fn tap_count(name: &str) -> Option<usize> {
    match name {
        "normal_from_height" => Some(4),
        "curvature" => Some(5),
        "ao_from_height" => Some(17),
        _ => None,
    }
}

/// Is `name` a multi-pass builtin, lowered by [`Lowerer::multipass`]?
fn is_multipass(name: &str) -> bool {
    matches!(name, "blur" | "distance_transform") || is_erosion(name)
}

/// Is `name` an erosion builtin (docs/design/passes.md)?
fn is_erosion(name: &str) -> bool {
    matches!(
        name,
        "erode_thermal" | "erode_hydraulic" | "erosion_flow" | "erosion_deposit"
    )
}

/// The grid of an erosion builtin outside a `pass` item: 512² (docs/design/passes.md,
/// item 3).
pub const EROSION_RES: u32 = 512;

/// The channels of a multi-pass builtin's input and result.
fn operator_channels(call: &TCall) -> usize {
    match call.builtin.name {
        "blur" => call.t.components(),
        _ => 1,
    }
}

/// Add every literal ([`TKind::Literal`]) that `e` uses, directly or
/// through lets (into `lets`), to `out`, as [`param_refs`] does for params.
/// A literal inside a pass never reaches its readers' constants.
pub fn literal_refs(
    e: &TExpr,
    lets: &[TExpr],
    memo: &mut HashMap<usize, Vec<Span>>,
    out: &mut BTreeSet<Span>,
) {
    match &e.kind {
        TKind::Literal(_) => {
            out.insert(e.span);
        }
        TKind::Let(i) => {
            if !memo.contains_key(i) {
                let mut own = BTreeSet::new();
                if let Some(l) = lets.get(*i) {
                    literal_refs(l, lets, memo, &mut own);
                }
                memo.insert(*i, own.into_iter().collect());
            }
            out.extend(memo[i].iter().copied());
        }
        TKind::Cast(a) | TKind::Neg(a) | TKind::Swizzle(a, _) => literal_refs(a, lets, memo, out),
        TKind::Arith(_, a, b) => {
            literal_refs(a, lets, memo, out);
            literal_refs(b, lets, memo, out);
        }
        TKind::Call(c) => {
            for a in &c.args {
                match a {
                    TArg::Expr(x) => literal_refs(x, lets, memo, out),
                    TArg::Stops(stops) => {
                        for (t, v) in stops {
                            literal_refs(t, lets, memo, out);
                            literal_refs(v, lets, memo, out);
                        }
                    }
                    TArg::Enum(..) | TArg::Path(..) | TArg::Image(_) | TArg::Hex(..) => {}
                }
            }
        }
        TKind::Number(_)
        | TKind::Color(_)
        | TKind::Param { .. }
        | TKind::Uv
        | TKind::Texel
        | TKind::Pass(_)
        | TKind::Error => {}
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
