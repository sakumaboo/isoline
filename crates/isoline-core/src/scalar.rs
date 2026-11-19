//! Reference scalar semantics for every IR op. The constant folder and the CPU
//! backend both call these, and the WGSL codegen mirrors them exactly. All
//! transcendental functions go through `libm` so results are platform-independent.

use crate::ir::{BinOp, TernOp, UnOp};

#[inline(always)]
pub fn un(op: UnOp, x: f32) -> f32 {
    match op {
        UnOp::Neg => -x,
        UnOp::Abs => libm::fabsf(x),
        UnOp::Floor => libm::floorf(x),
        UnOp::Ceil => libm::ceilf(x),
        UnOp::Fract => x - libm::floorf(x),
        UnOp::Round => round_half_even(x),
        UnOp::Trunc => libm::truncf(x),
        UnOp::Sqrt => libm::sqrtf(x),
        UnOp::Sin => libm::sinf(x),
        UnOp::Cos => libm::cosf(x),
        UnOp::Tan => libm::tanf(x),
        UnOp::Exp => libm::expf(x),
        UnOp::Log => libm::logf(x),
        UnOp::Sign => {
            if x > 0.0 {
                1.0
            } else if x < 0.0 {
                -1.0
            } else {
                0.0
            }
        }
    }
}

/// WGSL `round` rounds half to even; match it.
#[inline(always)]
fn round_half_even(x: f32) -> f32 {
    let r = libm::roundf(x);
    if libm::fabsf(x - libm::truncf(x)) == 0.5 {
        2.0 * libm::roundf(x * 0.5)
    } else {
        r
    }
}

#[inline(always)]
pub fn bin(op: BinOp, a: f32, b: f32) -> f32 {
    match op {
        BinOp::Add => a + b,
        BinOp::Sub => a - b,
        BinOp::Mul => a * b,
        BinOp::Div => a / b,
        BinOp::Min => min(a, b),
        BinOp::Max => max(a, b),
        BinOp::Pow => libm::powf(a, b),
        BinOp::Atan2 => libm::atan2f(a, b),
        BinOp::Mod => a - b * libm::floorf(a / b),
        // step(edge, x)
        BinOp::Step => {
            if b >= a {
                1.0
            } else {
                0.0
            }
        }
    }
}

#[inline(always)]
fn min(a: f32, b: f32) -> f32 {
    if b < a { b } else { a }
}

#[inline(always)]
fn max(a: f32, b: f32) -> f32 {
    if b > a { b } else { a }
}

#[inline(always)]
pub fn tern(op: TernOp, a: f32, b: f32, c: f32) -> f32 {
    match op {
        TernOp::Clamp => min(max(a, b), c),
        TernOp::Mix => a + (b - a) * c,
        TernOp::Smoothstep => {
            let t = min(max((c - a) / (b - a), 0.0), 1.0);
            t * t * (3.0 - 2.0 * t)
        }
        TernOp::Select => {
            if a > 0.0 {
                b
            } else {
                c
            }
        }
    }
}
