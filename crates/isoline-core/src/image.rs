//! Baked results: planar `f32` channels shared by every backend and by `isoline-io`.

use crate::ir::Program;
use crate::types::Type;

/// The `uv` coordinate of the centre of pixel `i` along an axis of `n` pixels.
/// Every backend must compute this exactly the same way.
#[inline(always)]
pub fn pixel_center(i: u32, n: u32) -> f32 {
    (i as f32 + 0.5) / n as f32
}

/// The result of baking a [`Program`]: every output channel as a plane of
/// `width * height` floats, row-major, stored channel after channel in output order.
#[derive(Clone, Debug, PartialEq)]
pub struct Baked {
    pub width: u32,
    pub height: u32,
    pub outputs: Vec<BakedOutput>,
    /// `channels * width * height` floats.
    pub data: Vec<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BakedOutput {
    pub name: String,
    pub ty: Type,
    /// Index of this output's first channel plane in [`Baked::data`].
    pub first_channel: usize,
    pub channels: usize,
}

impl Baked {
    /// An all-zero result laid out for `program`'s outputs.
    pub fn new(program: &Program, width: u32, height: u32) -> Baked {
        let mut first = 0;
        let outputs = program
            .outputs
            .iter()
            .map(|o| {
                let b = BakedOutput {
                    name: o.name.clone(),
                    ty: o.ty,
                    first_channel: first,
                    channels: o.regs.len(),
                };
                first += o.regs.len();
                b
            })
            .collect();
        Baked {
            width,
            height,
            outputs,
            data: vec![0.0; first * width as usize * height as usize],
        }
    }

    pub fn plane_len(&self) -> usize {
        self.width as usize * self.height as usize
    }

    /// Channel plane `c` (global channel index).
    pub fn plane(&self, c: usize) -> &[f32] {
        let n = self.plane_len();
        &self.data[c * n..(c + 1) * n]
    }

    pub fn output(&self, name: &str) -> Option<&BakedOutput> {
        self.outputs.iter().find(|o| o.name == name)
    }

    /// The planes of one output.
    pub fn output_planes(&self, o: &BakedOutput) -> Vec<&[f32]> {
        (0..o.channels)
            .map(|k| self.plane(o.first_channel + k))
            .collect()
    }
}
