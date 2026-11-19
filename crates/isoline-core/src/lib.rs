//! Core of the isoline compiler: value types, the scalar SSA IR, the IR builder
//! (hash-consing + constant folding), dead-code elimination, the reference
//! scalar semantics shared by the constant folder and the CPU backend, and the
//! reference noise intrinsics.

pub mod image;
pub mod ir;
pub mod noise;
pub mod scalar;
pub mod types;

pub use image::{Baked, BakedOutput, pixel_center};
pub use ir::{BinOp, Builder, Intrinsic, Op, Output, Program, Reg, TernOp, UnOp};
pub use types::Type;
