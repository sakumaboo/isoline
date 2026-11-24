//! Running a [`Staged`] program with a caller in the loop (docs/design/passes.md):
//! reusing pass results kept from an earlier bake, reporting
//! progress between stages, and stopping early.
//!
//! The backends' stage runners (`isoline_cpu::bake_staged_with`,
//! `Gpu::bake_staged_with`) take a [`StageHooks`]; everything here is pure,
//! so the rules are tested once, without a backend:
//!
//! - [`pass_keys`] gives each pass a key that changes exactly when its
//!   texels can: its IR, the values of the uniform slots it reads, its grid
//!   (with `auto` resolved to the bake size), addressing and channels, the
//!   image it decodes, and the keys of the passes it reads. Uniform slots
//!   enter by value, not by index, so the same pass lowered into two
//!   programs (the preview and the thumbnails) has one key.
//! - [`plan`] decides which passes a bake runs, given those it already has:
//!   a kept pass is reused, and the passes only it reads are not run at all.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use crate::ir::{Op, PassKind, Program, Scalar, Staged};

/// What a stage runner reports before each step (docs/design/passes.md).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress<'a> {
    /// Passes run so far in this bake.
    pub done: usize,
    /// Passes this bake runs (kept ones excluded).
    pub total: usize,
    /// The pass about to run, or `None` before the output stage.
    pub next: Option<&'a str>,
}

/// The caller's side of a staged bake. `T` is the backend's texture (a CPU
/// [`crate::Texture`], a GPU texture handle). Every method has a default
/// that keeps nothing and never stops.
pub trait StageHooks<T> {
    /// A result for pass `pass` kept from an earlier bake, if any.
    fn cached(&mut self, _pass: usize) -> Option<T> {
        None
    }

    /// Pass `pass` was computed (a GPU runner calls this once the
    /// submission that wrote it is submitted).
    fn computed(&mut self, _pass: usize, _texture: &T) {}

    /// Called before each pass the bake runs (on the GPU, before each
    /// submission), and once before the output stage. Returning `false`
    /// stops the bake there: passes already computed have been handed to
    /// [`Self::computed`], and the bake returns no image.
    fn proceed(&mut self, _progress: Progress<'_>) -> bool {
        true
    }
}

/// Hooks that keep nothing and never stop: a plain bake.
pub struct NoHooks;

impl<T> StageHooks<T> for NoHooks {}

/// Which passes a bake runs (see [`plan`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// Pass `k` is computed by this bake.
    pub run: Vec<bool>,
    /// Pass `k` is read and comes from the caller.
    pub reuse: Vec<bool>,
    /// For each pass, the last stage of this bake that reads it
    /// (`passes.len()` is the output stage); `0` for a pass nothing reads.
    pub last: Vec<usize>,
}

impl Plan {
    /// How many passes this bake runs.
    pub fn runs(&self) -> usize {
        self.run.iter().filter(|&&r| r).count()
    }
}

/// Plan a bake of `staged` when the passes with `have[k]` are already
/// available. The output stage needs the passes it reads; a needed pass
/// that is available is reused, and one that is not runs and needs the
/// passes it reads in turn. So a kept pass also spares everything upstream
/// of it that nothing else needs.
///
/// # Panics
/// If `have` is not one flag per pass.
pub fn plan(staged: &Staged, have: &[bool]) -> Plan {
    let n = staged.passes.len();
    assert_eq!(have.len(), n, "one flag per pass");
    let mut wanted = vec![false; n];
    for p in staged.main.passes_read() {
        wanted[p as usize] = true;
    }
    // Passes are in topological order: a reader comes after what it reads.
    for k in (0..n).rev() {
        if wanted[k] && !have[k] {
            for p in staged.passes[k].passes_read() {
                wanted[p as usize] = true;
            }
        }
    }
    let run: Vec<bool> = (0..n).map(|k| wanted[k] && !have[k]).collect();
    let reuse: Vec<bool> = (0..n).map(|k| wanted[k] && have[k]).collect();
    let mut last = vec![0; n];
    for (stage, ran) in run.iter().copied().chain([true]).enumerate() {
        if ran {
            for p in staged.stage_reads(stage) {
                last[p as usize] = stage;
            }
        }
    }
    Plan { run, reuse, last }
}

/// A key per pass for a bake at `width × height` (see the module docs):
/// equal keys mean equal texels on one backend.
pub fn pass_keys(staged: &Staged, width: u32, height: u32) -> Vec<u64> {
    let uniforms = &staged.main.uniforms;
    let scalar = |s: Scalar, h: &mut DefaultHasher| s.value(uniforms).to_bits().hash(h);
    let mut keys: Vec<u64> = Vec::with_capacity(staged.passes.len());
    for pass in &staged.passes {
        let mut h = DefaultHasher::new();
        "isoline pass v1".hash(&mut h);
        pass.res.size(width, height).hash(&mut h);
        pass.addr.hash(&mut h);
        pass.channels.hash(&mut h);
        match &pass.kind {
            PassKind::Eval(p) => {
                "eval".hash(&mut h);
                hash_program(p, uniforms, &keys, &mut h);
            }
            PassKind::Image(img) => {
                "image".hash(&mut h);
                (img.width, img.height, img.hash).hash(&mut h);
            }
            &PassKind::Blur {
                src,
                axis,
                kind,
                radius,
            } => {
                "blur".hash(&mut h);
                (keys[src as usize], axis, kind).hash(&mut h);
                scalar(radius, &mut h);
            }
            &PassKind::EdtColumns { src, threshold } => {
                "edt columns".hash(&mut h);
                keys[src as usize].hash(&mut h);
                scalar(threshold, &mut h);
            }
            &PassKind::EdtRows { src } => {
                "edt rows".hash(&mut h);
                keys[src as usize].hash(&mut h);
            }
            &PassKind::Thermal { src, stage, args } => {
                "thermal".hash(&mut h);
                (keys[src as usize], stage).hash(&mut h);
                for s in [args.talus, args.rate, args.scale] {
                    scalar(s, &mut h);
                }
            }
            &PassKind::Hydraulic {
                stage,
                state,
                flux,
                step,
                args,
            } => {
                "hydraulic".hash(&mut h);
                let flux = flux.map(|f| keys[f as usize]);
                (stage, keys[state as usize], flux, step).hash(&mut h);
                for s in [
                    args.rain,
                    args.capacity,
                    args.dissolve,
                    args.deposit,
                    args.evaporate,
                    args.scale,
                    args.seed,
                ] {
                    scalar(s, &mut h);
                }
            }
        }
        keys.push(h.finish());
    }
    keys
}

/// Hash a pass's program: its ops with uniform slots by value and passes by
/// key, then its output registers.
fn hash_program(p: &Program, uniforms: &[f32], keys: &[u64], h: &mut DefaultHasher) {
    p.ops.len().hash(h);
    for op in &p.ops {
        match *op {
            Op::Param(k) => ("param", uniforms[k as usize].to_bits()).hash(h),
            Op::Sample { pass, chan, u, v } => ("sample", keys[pass as usize], chan, u, v).hash(h),
            Op::Load { pass, chan } => ("load", keys[pass as usize], chan).hash(h),
            ref op => op.hash(h),
        }
    }
    for o in &p.outputs {
        o.regs.hash(h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Builder, Kernel, Output, Res};
    use crate::{Addr, Axis, BinOp, BlurKind, Type};

    /// How the chain's blur radius is given.
    #[derive(Clone, Copy)]
    enum Radius {
        Const(f32),
        /// In uniform slot 0 or 1; the other slot holds `other`.
        Slot {
            slot: u32,
            value: f32,
            other: f32,
        },
    }

    /// `src → blur x → blur y`; `main` reads the blur (and, with
    /// `also_src`, the source too).
    fn blur_chain(radius: Radius, also_src: bool) -> Staged {
        let mut b = Builder::new();
        let (u, v) = (b.coord_u(), b.coord_v());
        let r = match radius {
            Radius::Const(c) => {
                b.param(9.0);
                b.constant(c)
            }
            Radius::Slot {
                slot: 0,
                value,
                other,
            } => {
                let r = b.param(value);
                b.param(other);
                r
            }
            Radius::Slot { value, other, .. } => {
                b.param(other);
                b.param(value)
            }
        };
        let k = b.constant(2.0);
        let x = b.bin(BinOp::Mul, u, k);
        let src = b.eval_pass("src", Type::Float, vec![x], Res::Auto, Addr::Wrap);
        let blur = |b: &mut Builder, name: &str, src, axis| {
            b.kernel_pass(
                name,
                Type::Float,
                Kernel::Blur {
                    src,
                    axis,
                    kind: BlurKind::Gaussian,
                    radius: r,
                },
            )
        };
        let bx = blur(&mut b, "bx", src, Axis::X);
        let by = blur(&mut b, "by", bx, Axis::Y);
        let mut o = b.read(by, 0, u, v, Res::Auto);
        if also_src {
            let s = b.read(src, 0, u, v, Res::Auto);
            o = b.bin(BinOp::Add, o, s);
        }
        let o = b.bin(BinOp::Add, o, u);
        let s = b.finish_staged(vec![Output {
            name: "o".into(),
            ty: Type::Float,
            regs: vec![o],
        }]);
        s.validate().unwrap();
        assert_eq!(s.passes.len(), 3);
        s
    }

    fn keys(s: &Staged) -> Vec<u64> {
        pass_keys(s, 64, 64)
    }

    #[test]
    fn keys_follow_the_ir_the_size_and_the_slots_read() {
        let a = blur_chain(Radius::Const(0.01), false);
        let ka = keys(&a);
        assert_eq!(ka, keys(&a.clone()), "deterministic");
        assert!(ka[0] != ka[1] && ka[1] != ka[2], "{ka:?}");
        // `auto` passes follow the bake size.
        assert_ne!(pass_keys(&a, 32, 32), ka);
        // A different radius changes the blurs, not their source.
        let kb = keys(&blur_chain(Radius::Const(0.02), false));
        assert_eq!(kb[0], ka[0]);
        assert_ne!(kb[1], ka[1]);
        assert_ne!(kb[2], ka[2]);
        // A uniform slot counts by value, whatever its index.
        let slot = |slot, value, other| blur_chain(Radius::Slot { slot, value, other }, false);
        let k1 = keys(&slot(0, 0.01, 7.0));
        assert_eq!(k1, keys(&slot(1, 0.01, 7.0)));
        assert_eq!(k1, ka, "a slot holding 0.01 is the constant 0.01");
        let k2 = keys(&slot(0, 0.03, 7.0));
        assert_eq!(k2[0], k1[0]);
        assert_ne!(k2[1], k1[1]);
        assert_ne!(k2[2], k1[2]);
        // A slot no pass reads leaves every key alone.
        assert_eq!(keys(&slot(0, 0.01, 8.0)), k1);
        // Reading the source from main as well changes no pass.
        assert_eq!(keys(&blur_chain(Radius::Const(0.01), true)), ka);
    }

    /// A pass on a fixed grid whose program reads uniform slot `slot`.
    fn fixed(value: f32, slot: u32, res: u32) -> Staged {
        let mut b = Builder::new();
        let (u, v) = (b.coord_u(), b.coord_v());
        let (p0, p1) = (b.param(0.0), b.param(0.0));
        let p = if slot == 0 { p0 } else { p1 };
        let x = b.bin(BinOp::Mul, u, p);
        let pass = b.eval_pass("p", Type::Float, vec![x], Res::Fixed(res), Addr::Clamp);
        let o = b.read(pass, 0, u, v, Res::Auto);
        let mut s = b.finish_staged(vec![Output {
            name: "o".into(),
            ty: Type::Float,
            regs: vec![o],
        }]);
        let mut uniforms = vec![5.0, 5.0];
        uniforms[slot as usize] = value;
        s.main.uniforms = uniforms.clone();
        if let PassKind::Eval(p) = &mut s.passes[0].kind {
            p.uniforms = uniforms;
        }
        s.validate().unwrap();
        s
    }

    #[test]
    fn a_param_in_a_pass_program_counts_by_value() {
        let k = |s: Staged| pass_keys(&s, 8, 8)[0];
        assert_eq!(k(fixed(0.5, 0, 16)), k(fixed(0.5, 0, 16)));
        assert_eq!(k(fixed(0.5, 0, 16)), k(fixed(0.5, 1, 16)));
        assert_ne!(k(fixed(0.5, 0, 16)), k(fixed(0.6, 0, 16)));
        assert_ne!(k(fixed(0.5, 0, 16)), k(fixed(0.5, 0, 32)));
        // A fixed grid does not follow the bake size.
        let s = fixed(0.5, 0, 16);
        assert_eq!(pass_keys(&s, 8, 8), pass_keys(&s, 256, 100));
    }

    #[test]
    fn plans_reuse_kept_passes_and_skip_what_only_they_read() {
        let s = blur_chain(Radius::Const(0.01), false);
        // Nothing kept: everything runs; each pass is freed after its reader.
        let p = plan(&s, &[false; 3]);
        assert_eq!(p.run, vec![true; 3]);
        assert_eq!(p.reuse, vec![false; 3]);
        assert_eq!(p.last, vec![1, 2, 3]);
        assert_eq!(p.runs(), 3);
        // The final blur kept: nothing runs.
        let p = plan(&s, &[false, false, true]);
        assert_eq!(p.run, vec![false; 3]);
        assert_eq!(p.reuse, vec![false, false, true]);
        assert_eq!(p.runs(), 0);
        // Only the source kept: the blurs run.
        let p = plan(&s, &[true, false, false]);
        assert_eq!(p.run, vec![false, true, true]);
        assert_eq!(p.reuse, vec![true, false, false]);
        // Main reads the source too: with the blur kept, the source still
        // runs, and the first blur, which only the kept one reads, does not.
        let s = blur_chain(Radius::Const(0.01), true);
        let p = plan(&s, &[false, false, true]);
        assert_eq!(p.run, vec![true, false, false]);
        assert_eq!(p.reuse, vec![false, false, true]);
        assert_eq!(p.last, vec![3, 0, 3]);
    }
}
