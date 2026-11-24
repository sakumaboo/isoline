//! Textures: `f32` planes on a grid, read back by texel loads and bilinear
//! sampling (docs/design/passes.md).
//!
//! This is the reference for every backend. The CPU evaluates
//! [`Op::Sample`](crate::Op::Sample) and [`Op::Load`](crate::Op::Load) with
//! these functions; the GPU mirrors them in WGSL with `textureLoad` and the
//! same arithmetic, never with a hardware sampler (docs/design/passes.md). Passes use
//! them, and so can any other grid of values read as a field (image inputs).
//!
//! Grid conventions are those of output pixels (docs/design/backends.md): texel `(i, j)` of a
//! `W×H` texture sits at `uv = ((i + 0.5)/W, (j + 0.5)/H)`.
//!
//! **Texel indices.** A coordinate is turned into texel space with
//! `x = u·W − 0.5` (bilinear) or `x = u·W` (load), then `floor`, then a
//! saturating conversion to `i32` (NaN gives `0`). Indices are mapped into
//! range with [`Addr`]: an integer Euclidean modulo for `Wrap`, so a wrapped
//! texture is exactly periodic, and a clamp to the edge for `Clamp`.
//! Coordinates beyond about `±2^24` texels lose precision and are not
//! meaningful.

use std::fmt;
use std::sync::Arc;

use crate::ir::TernOp;
use crate::scalar;

/// How texel indices outside the grid are mapped back into it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Addr {
    /// Periodic: index `i` reads `i mod n` (Euclidean).
    Wrap,
    /// Clamp to the edge: index `i` reads `clamp(i, 0, n − 1)`.
    Clamp,
}

impl Addr {
    /// Map texel index `i` into `0..n` (`n > 0`).
    #[inline(always)]
    pub fn index(self, i: i64, n: u32) -> usize {
        let n = n as i64;
        match self {
            Addr::Wrap => i.rem_euclid(n) as usize,
            Addr::Clamp => i.clamp(0, n - 1) as usize,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Addr::Wrap => "wrap",
            Addr::Clamp => "clamp",
        }
    }
}

/// `floor(x)` as an integer texel index (saturating; NaN gives `0`).
#[inline(always)]
fn floor_index(x: f32) -> i64 {
    libm::floorf(x) as i32 as i64
}

/// A `width × height` grid of `channels` planes of `f32`, stored channel
/// after channel, each plane row-major: the layout of [`crate::Baked::data`].
#[derive(Clone, Debug, PartialEq)]
pub struct Texture {
    pub width: u32,
    pub height: u32,
    pub channels: usize,
    pub addr: Addr,
    /// `channels * width * height` floats, shared: an image input's
    /// texture is a view of its decoded planes, not a copy.
    pub data: Arc<Vec<f32>>,
}

impl Texture {
    /// A texture over `data` (channel-major planes).
    ///
    /// # Panics
    /// If the size is zero or `data` has the wrong length.
    pub fn new(width: u32, height: u32, channels: usize, addr: Addr, data: Vec<f32>) -> Texture {
        Texture::shared(width, height, channels, addr, Arc::new(data))
    }

    /// [`Texture::new`] over planes that are shared with other textures.
    ///
    /// # Panics
    /// If the size is zero or `data` has the wrong length.
    pub fn shared(
        width: u32,
        height: u32,
        channels: usize,
        addr: Addr,
        data: Arc<Vec<f32>>,
    ) -> Texture {
        assert!(width > 0 && height > 0, "a texture cannot be empty");
        assert_eq!(
            data.len(),
            channels * width as usize * height as usize,
            "texture data has the wrong length"
        );
        Texture {
            width,
            height,
            channels,
            addr,
            data,
        }
    }

    /// Channel plane `c`.
    pub fn plane(&self, c: usize) -> &[f32] {
        let n = self.width as usize * self.height as usize;
        &self.data[c * n..(c + 1) * n]
    }

    /// The value of channel `c` at texel `(i, j)`, after addressing.
    #[inline(always)]
    pub fn texel(&self, c: usize, i: i64, j: i64) -> f32 {
        let x = self.addr.index(i, self.width);
        let y = self.addr.index(j, self.height);
        let w = self.width as usize;
        self.data[(c * self.height as usize + y) * w + x]
    }

    /// The texel that contains `(u, v)` (an exact read, no filtering).
    ///
    /// At the centre of pixel `(x, y)` of a `W×H` image, with the texture
    /// also `W×H`, this is exactly texel `(x, y)`: `floor(((x + 0.5)/W)·W)`
    /// is `x` in `f32` for every `x < 2^22`. This is the aligned read of
    /// docs/design/passes.md ([`crate::Op::Load`]).
    #[inline(always)]
    pub fn load(&self, c: usize, u: f32, v: f32) -> f32 {
        let i = floor_index(u * self.width as f32);
        let j = floor_index(v * self.height as f32);
        self.texel(c, i, j)
    }

    /// Bilinear sample of channel `c` at `(u, v)` ([`crate::Op::Sample`]).
    ///
    /// The four nearest texel centres are blended with weights computed in
    /// `f32`, in this order (the GPU repeats it exactly):
    ///
    /// ```text
    /// x  = u·W − 0.5          y  = v·H − 0.5
    /// i  = floor(x)           j  = floor(y)
    /// fx = x − i              fy = y − j
    /// top = mix(t(i, j),   t(i+1, j),   fx)
    /// bot = mix(t(i, j+1), t(i+1, j+1), fx)
    /// result = mix(top, bot, fy)            // mix(a, b, t) = a + (b − a)·t
    /// ```
    ///
    /// With `fx = fy = 0` (a sample at a texel centre that lands exactly) the
    /// result is that texel's value exactly.
    #[inline(always)]
    pub fn sample(&self, c: usize, u: f32, v: f32) -> f32 {
        let x = u * self.width as f32 - 0.5;
        let y = v * self.height as f32 - 0.5;
        let fl_x = libm::floorf(x);
        let fl_y = libm::floorf(y);
        let fx = x - fl_x;
        let fy = y - fl_y;
        let i = fl_x as i32 as i64;
        let j = fl_y as i32 as i64;
        let mix = |a, b, t| scalar::tern(TernOp::Mix, a, b, t);
        let top = mix(self.texel(c, i, j), self.texel(c, i + 1, j), fx);
        let bot = mix(self.texel(c, i, j + 1), self.texel(c, i + 1, j + 1), fx);
        mix(top, bot, fy)
    }
}

/// A decoded image input (`image("x.png")`, docs/design/compiler.md): four
/// planes of linear `f32` (R, G, B, A, channel-major like [`Texture`]),
/// already converted from the file's colour space on the host, so every
/// backend reads exactly the same values.
///
/// Two images are the same input when their size and [`ImageData::hash`]
/// agree: the hash covers the file's bytes and the colour space it was
/// decoded with, and it is what build stamps see (docs/guides/cli.md).
#[derive(Clone)]
pub struct ImageData {
    /// The path as written in the graph (for `isoline ir` and messages).
    pub name: String,
    pub width: u32,
    pub height: u32,
    /// `4 · width · height` floats.
    pub data: Arc<Vec<f32>>,
    /// FNV-1a 64 of the file's bytes and the colour space.
    pub hash: u64,
}

impl ImageData {
    /// Channels per image: always RGBA.
    pub const CHANNELS: usize = 4;

    /// An image over `data` (RGBA planes).
    ///
    /// # Panics
    /// If the size is zero or `data` has the wrong length.
    pub fn new(name: &str, width: u32, height: u32, data: Vec<f32>, hash: u64) -> ImageData {
        assert!(width > 0 && height > 0, "an image cannot be empty");
        assert_eq!(
            data.len(),
            Self::CHANNELS * width as usize * height as usize,
            "image data has the wrong length"
        );
        ImageData {
            name: name.to_string(),
            width,
            height,
            data: Arc::new(data),
            hash,
        }
    }

    /// The image as a texture with `addr` addressing (no copy).
    pub fn texture(&self, addr: Addr) -> Texture {
        Texture::shared(
            self.width,
            self.height,
            Self::CHANNELS,
            addr,
            self.data.clone(),
        )
    }
}

/// How an image file's colour values are turned into linear values
/// (docs/design/compiler.md). Alpha is always linear.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ColorSpace {
    /// Decode RGB with the sRGB transfer function (colour textures).
    Srgb,
    /// Use the values as stored (data: heights, masks, normals).
    Linear,
}

impl ColorSpace {
    pub fn name(self) -> &'static str {
        match self {
            ColorSpace::Srgb => "srgb",
            ColorSpace::Linear => "linear",
        }
    }
}

/// Reads image inputs for the compiler. The CLI and the editor use the file
/// loader in `isoline-io`; tests can supply images from memory.
pub trait ImageLoader: Send + Sync {
    /// Decode the image at `path` into linear RGBA. `space` is the colour
    /// space asked for, or `None` for the file's own (sRGB for PNG, linear
    /// for EXR). `Err` is a short message for a diagnostic, such as
    /// "no such file" or "not a PNG or EXR file".
    fn load(
        &self,
        path: &std::path::Path,
        space: Option<ColorSpace>,
    ) -> Result<Arc<ImageData>, String>;
}

impl PartialEq for ImageData {
    fn eq(&self, other: &ImageData) -> bool {
        (self.width, self.height, self.hash) == (other.width, other.height, other.hash)
    }
}

impl fmt::Debug for ImageData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "ImageData({:?}, {}×{}, {:016x})",
            self.name, self.width, self.height, self.hash
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pixel_center;

    /// A 4×3 two-channel texture: channel 0 is `10·j + i`, channel 1 its negation.
    fn grid(addr: Addr) -> Texture {
        let (w, h) = (4u32, 3u32);
        let mut data = Vec::new();
        for sign in [1.0, -1.0] {
            for j in 0..h {
                for i in 0..w {
                    data.push(sign * (10 * j + i) as f32);
                }
            }
        }
        Texture::new(w, h, 2, addr, data)
    }

    #[test]
    fn addressing() {
        assert_eq!(Addr::Wrap.index(-1, 4), 3);
        assert_eq!(Addr::Wrap.index(4, 4), 0);
        assert_eq!(Addr::Wrap.index(-9, 4), 3);
        assert_eq!(Addr::Clamp.index(-1, 4), 0);
        assert_eq!(Addr::Clamp.index(7, 4), 3);
        assert_eq!(Addr::Clamp.index(2, 4), 2);
    }

    #[test]
    fn load_reads_pixel_centres_exactly() {
        // The aligned read: at every pixel centre of a same-size grid, `load`
        // is that texel, for sizes that do and do not divide evenly.
        for n in [1u32, 3, 7, 10, 100, 333, 1000, 1023, 1024, 4097, 16384] {
            for x in 0..n {
                let u = pixel_center(x, n);
                assert_eq!(libm::floorf(u * n as f32) as u32, x, "n={n} x={x}");
            }
        }
        let t = grid(Addr::Clamp);
        for j in 0..3 {
            for i in 0..4 {
                let (u, v) = (pixel_center(i, 4), pixel_center(j, 3));
                assert_eq!(t.load(0, u, v), (10 * j + i) as f32);
                assert_eq!(t.load(1, u, v), -((10 * j + i) as f32));
            }
        }
    }

    #[test]
    fn load_addressing() {
        let (w, c) = (grid(Addr::Wrap), grid(Addr::Clamp));
        // One period to the right / below reads the same texel when wrapped.
        let (u, v) = (pixel_center(0, 4), pixel_center(2, 3));
        assert_eq!(w.load(0, u + 1.0, v), w.load(0, u, v));
        assert_eq!(w.load(0, u, v - 1.0), w.load(0, u, v));
        assert_eq!(w.load(0, -0.01, v), 23.0);
        assert_eq!(c.load(0, -0.01, v), 20.0);
        assert_eq!(c.load(0, 5.0, 5.0), 23.0);
    }

    #[test]
    fn sample_at_texel_centres_is_exact() {
        // Power-of-two sizes: `(i + 0.5)/W · W − 0.5` is exactly `i`.
        let mut data = Vec::new();
        for k in 0..64 * 32 {
            data.push(libm::sinf(k as f32 * 0.37));
        }
        let t = Texture::new(64, 32, 1, Addr::Wrap, data);
        for j in 0..32 {
            for i in 0..64 {
                let (u, v) = (pixel_center(i, 64), pixel_center(j, 32));
                assert_eq!(
                    t.sample(0, u, v).to_bits(),
                    t.texel(0, i as i64, j as i64).to_bits()
                );
            }
        }
    }

    #[test]
    fn sample_interpolates_bilinearly() {
        let t = grid(Addr::Clamp);
        // Halfway between texels (1, 1) and (2, 1): u = 2/4, v = 1.5/3.
        assert_eq!(t.sample(0, 0.5, 0.5), 11.5);
        // The middle of four texels (1..2, 0..1).
        assert_eq!(t.sample(0, 0.5, 1.0 / 3.0), 6.5);
        assert_eq!(t.sample(1, 0.5, 1.0 / 3.0), -6.5);
        // A quarter of the way from (0, 0) to (1, 0).
        assert_eq!(t.sample(0, 0.1875, 0.5 / 3.0), 0.25);
    }

    #[test]
    fn sample_edges() {
        let (w, c) = (grid(Addr::Wrap), grid(Addr::Clamp));
        let v = pixel_center(1, 3);
        // At u = 0 the sample is halfway between the first and the last
        // column when wrapped, and the first column when clamped.
        assert_eq!(w.sample(0, 0.0, v), (10.0 + 13.0) / 2.0);
        assert_eq!(c.sample(0, 0.0, v), 10.0);
        // Same at u = 1, the other side of the seam.
        assert_eq!(w.sample(0, 1.0, v), (10.0 + 13.0) / 2.0);
        assert_eq!(c.sample(0, 1.0, v), 13.0);
        // Far outside, clamped reads the corner texel.
        assert_eq!(c.sample(0, -3.0, 9.0), 20.0);
        // Wrap is exactly periodic, in both axes, also between texel centres
        // (at coordinates where `u + 1` itself is exact in f32).
        for (u, v) in [(0.0, 0.0), (0.125, 0.75), (0.9375, 0.5), (0.5, 0.0625)] {
            let s = w.sample(0, u, v);
            assert_eq!(w.sample(0, u + 1.0, v), s, "u={u}");
            assert_eq!(w.sample(0, u, v - 1.0), s, "v={v}");
            assert_eq!(w.sample(0, u - 2.0, v + 3.0), s);
        }
    }

    #[test]
    fn non_finite_coordinates_do_not_panic() {
        let t = grid(Addr::Wrap);
        assert!(t.sample(0, f32::NAN, 0.5).is_nan());
        let _ = t.sample(0, f32::INFINITY, f32::NEG_INFINITY);
        let _ = t.load(0, f32::NAN, f32::INFINITY);
        let _ = grid(Addr::Clamp).sample(0, 1e30, -1e30);
    }
}
