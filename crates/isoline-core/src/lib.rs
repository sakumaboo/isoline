//! Core of the isoline compiler: value types, the scalar SSA IR, the IR builder
//! (hash-consing + constant folding), dead-code elimination, the reference
//! scalar semantics shared by the constant folder and the CPU backend, and the
//! reference noise intrinsics.

pub mod erosion;
pub mod image;
pub mod ir;
pub mod kernel;
pub mod noise;
pub mod sample;
pub mod scalar;
pub mod stages;
pub mod types;

pub use erosion::{HydraulicStage, ThermalStage};
pub use image::{Baked, BakedOutput, pixel_center};
pub use ir::{
    BinOp, Builder, HydraulicArgs, Intrinsic, Kernel, Op, Output, Pass, PassId, PassKind, Program,
    Reg, Res, Scalar, Staged, TernOp, ThermalArgs, UnOp,
};
pub use kernel::{Axis, BlurKind};
pub use sample::{Addr, ColorSpace, ImageData, ImageLoader, Texture};
pub use stages::{NoHooks, Plan, Progress, StageHooks};
pub use types::Type;
