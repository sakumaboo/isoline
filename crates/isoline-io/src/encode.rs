//! Encoding baked outputs to PNG and OpenEXR, deterministically.
//!
//! Default encoding by output type (docs/guides/tiling-and-outputs.md):
//!
//! | type          | PNG                          | EXR             |
//! |---------------|------------------------------|-----------------|
//! | float         | gray, 16-bit linear          | Y, f32          |
//! | sdf           | gray, 16-bit, `0.5 + d`      | Y, f32 (raw d)  |
//! | vec2          | RGB (B = 0), 8-bit linear    | R G, f32        |
//! | vec3          | RGB, 8-bit linear            | R G B, f32      |
//! | vec4          | RGBA, 8-bit linear           | R G B A, f32    |
//! | color         | RGB(A), 8-bit sRGB           | R G B (A), f32 linear |

use std::fmt;
use std::io::Cursor;

use isoline_core::{Baked, BakedOutput, Type};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Format {
    Png,
    Exr,
}

impl Format {
    pub fn ext(self) -> &'static str {
        match self {
            Format::Png => "png",
            Format::Exr => "exr",
        }
    }

    pub fn from_name(s: &str) -> Option<Format> {
        match s.to_ascii_lowercase().as_str() {
            "png" => Some(Format::Png),
            "exr" => Some(Format::Exr),
            _ => None,
        }
    }
}

impl fmt::Display for Format {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.ext())
    }
}

#[derive(Debug)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// Default bit depth for an output type in a format.
pub fn default_bits(format: Format, ty: Type) -> u8 {
    match format {
        Format::Png => match ty {
            Type::Float | Type::Int | Type::Sdf => 16,
            _ => 8,
        },
        Format::Exr => 32,
    }
}

/// Check that `bits` is valid for `format`.
pub fn validate_bits(format: Format, bits: u8) -> Result<(), Error> {
    let ok = match format {
        Format::Png => matches!(bits, 8 | 16),
        Format::Exr => matches!(bits, 16 | 32),
    };
    if ok {
        Ok(())
    } else {
        let allowed = match format {
            Format::Png => "8 or 16",
            Format::Exr => "16 (half) or 32 (float)",
        };
        Err(Error(format!(
            "{bits}-bit is not supported for {format} (use {allowed})"
        )))
    }
}

/// Linear → sRGB transfer function.
pub fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * libm::powf(c, 1.0 / 2.4) - 0.055
    }
}

/// `floor(clamp(v, 0, 1) * (2^bits - 1) + 0.5)`; NaN maps to 0.
pub fn quantize(v: f32, bits: u8) -> u16 {
    let max = ((1u32 << bits) - 1) as f32;
    let c = if v > 0.0 {
        if v < 1.0 { v } else { 1.0 }
    } else {
        0.0
    };
    libm::floorf(c * max + 0.5) as u16
}

/// The channels written for an output: `(planes, transfer)` after type rules.
struct Prepared {
    /// Values per channel, transformed (sRGB / sdf offset) but not quantised.
    planes: Vec<Vec<f32>>,
}

fn prepare(baked: &Baked, o: &BakedOutput, format: Format) -> Prepared {
    let src = baked.output_planes(o);
    let n = baked.plane_len();
    let mut planes: Vec<Vec<f32>> = match (o.ty, format) {
        (Type::Sdf, Format::Png) => vec![src[0].iter().map(|d| 0.5 + d).collect()],
        (Type::Vec2, Format::Png) => vec![src[0].to_vec(), src[1].to_vec(), vec![0.0; n]],
        (Type::Color, Format::Png) => {
            let mut p: Vec<Vec<f32>> = src[..3]
                .iter()
                .map(|c| c.iter().map(|&x| linear_to_srgb(x)).collect())
                .collect();
            p.push(src[3].to_vec());
            p
        }
        _ => src.iter().map(|c| c.to_vec()).collect(),
    };
    // Colours whose alpha is exactly 1 everywhere are written as RGB.
    if o.ty == Type::Color && planes[3].iter().all(|&a| a == 1.0) {
        planes.pop();
    }
    Prepared { planes }
}

/// 8-bit RGBA pixels showing exactly what the PNG for this output would show
/// (used by the editor preview).
pub fn display_rgba8(baked: &Baked, o: &BakedOutput) -> Vec<u8> {
    let p = prepare(baked, o, Format::Png);
    let n = baked.plane_len();
    let mut out = vec![255u8; n * 4];
    for i in 0..n {
        let q = |c: usize| quantize(p.planes[c][i], 8) as u8;
        let px = &mut out[i * 4..i * 4 + 4];
        match p.planes.len() {
            1 => {
                let g = q(0);
                px[..3].fill(g);
            }
            3 => {
                px[0] = q(0);
                px[1] = q(1);
                px[2] = q(2);
            }
            _ => {
                px[0] = q(0);
                px[1] = q(1);
                px[2] = q(2);
                px[3] = q(3);
            }
        }
    }
    out
}

/// Encode one output as PNG bytes.
pub fn encode_png(baked: &Baked, o: &BakedOutput, bits: u8) -> Result<Vec<u8>, Error> {
    validate_bits(Format::Png, bits)?;
    let p = prepare(baked, o, Format::Png);
    let color = match p.planes.len() {
        1 => png::ColorType::Grayscale,
        3 => png::ColorType::Rgb,
        4 => png::ColorType::Rgba,
        n => return Err(Error(format!("cannot write {n} channels to PNG"))),
    };
    let n = baked.plane_len();
    let nc = p.planes.len();
    let bytes_per = if bits == 16 { 2 } else { 1 };
    let mut data = vec![0u8; n * nc * bytes_per];
    for i in 0..n {
        for (c, plane) in p.planes.iter().enumerate() {
            let q = quantize(plane[i], bits);
            let at = (i * nc + c) * bytes_per;
            if bits == 16 {
                data[at..at + 2].copy_from_slice(&q.to_be_bytes());
            } else {
                data[at] = q as u8;
            }
        }
    }
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, baked.width, baked.height);
        enc.set_color(color);
        enc.set_depth(if bits == 16 {
            png::BitDepth::Sixteen
        } else {
            png::BitDepth::Eight
        });
        enc.set_compression(png::Compression::Balanced);
        if o.ty == Type::Color {
            enc.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
        }
        let mut w = enc.write_header().map_err(|e| Error(format!("png: {e}")))?;
        w.write_image_data(&data)
            .map_err(|e| Error(format!("png: {e}")))?;
        w.finish().map_err(|e| Error(format!("png: {e}")))?;
    }
    Ok(out)
}

/// Encode one output as OpenEXR bytes (`bits` 16 = half, 32 = float).
pub fn encode_exr(baked: &Baked, o: &BakedOutput, bits: u8) -> Result<Vec<u8>, Error> {
    use exr::prelude::*;
    validate_bits(Format::Exr, bits)?;
    let p = prepare(baked, o, Format::Exr);
    let names: &[&str] = match p.planes.len() {
        1 => &["Y"],
        2 => &["R", "G"],
        3 => &["R", "G", "B"],
        _ => &["R", "G", "B", "A"],
    };
    let channels: Vec<AnyChannel<FlatSamples>> = p
        .planes
        .into_iter()
        .zip(names)
        .map(|(plane, name)| {
            let samples = if bits == 16 {
                FlatSamples::F16(plane.into_iter().map(f16::from_f32).collect())
            } else {
                FlatSamples::F32(plane)
            };
            AnyChannel::new(*name, samples)
        })
        .collect();
    let size = (baked.width as usize, baked.height as usize);
    let layer = Layer::new(
        size,
        LayerAttributes::default(),
        exr::image::Encoding::SMALL_LOSSLESS,
        AnyChannels::sort(SmallVec::from_vec(channels)),
    );
    let image = Image::from_layer(layer);
    let mut out = Cursor::new(Vec::new());
    image
        .write()
        .non_parallel()
        .to_buffered(&mut out)
        .map_err(|e| Error(format!("exr: {e}")))?;
    Ok(out.into_inner())
}

/// Encode one output in `format` at `bits` (or the type's default).
pub fn encode(
    baked: &Baked,
    o: &BakedOutput,
    format: Format,
    bits: Option<u8>,
) -> Result<Vec<u8>, Error> {
    let bits = bits.unwrap_or_else(|| default_bits(format, o.ty));
    match format {
        Format::Png => encode_png(baked, o, bits),
        Format::Exr => encode_exr(baked, o, bits),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use isoline_core::{Builder, Output};

    fn baked(ty: Type, values: &[&[f32]]) -> (Baked, BakedOutput) {
        let mut b = Builder::new();
        let regs: Vec<u32> = (0..values.len()).map(|i| b.constant(i as f32)).collect();
        let p = b.finish(vec![Output {
            name: "o".into(),
            ty,
            regs,
        }]);
        let mut bk = Baked::new(&p, values[0].len() as u32, 1);
        for (c, v) in values.iter().enumerate() {
            bk.data[c * v.len()..(c + 1) * v.len()].copy_from_slice(v);
        }
        let o = bk.outputs[0].clone();
        (bk, o)
    }

    #[test]
    fn quantisation() {
        assert_eq!(quantize(0.0, 8), 0);
        assert_eq!(quantize(1.0, 8), 255);
        assert_eq!(quantize(0.5, 8), 128);
        assert_eq!(quantize(2.0, 16), 65535);
        assert_eq!(quantize(f32::NAN, 8), 0);
    }

    #[test]
    fn png_roundtrip_gray16_and_srgb() {
        let (b, o) = baked(Type::Float, &[&[0.0, 0.25, 1.0]]);
        let bytes = encode(&b, &o, Format::Png, None).unwrap();
        let dec = png::Decoder::new(Cursor::new(bytes));
        let mut r = dec.read_info().unwrap();
        assert_eq!(r.info().bit_depth, png::BitDepth::Sixteen);
        assert_eq!(r.info().color_type, png::ColorType::Grayscale);
        let mut buf = vec![0; r.output_buffer_size().unwrap()];
        r.next_frame(&mut buf).unwrap();
        assert_eq!(u16::from_be_bytes([buf[2], buf[3]]), quantize(0.25, 16));

        let (b, o) = baked(Type::Color, &[&[0.5], &[0.0], &[1.0], &[1.0]]);
        let bytes = encode(&b, &o, Format::Png, None).unwrap();
        let mut r = png::Decoder::new(Cursor::new(bytes)).read_info().unwrap();
        assert_eq!(
            r.info().color_type,
            png::ColorType::Rgb,
            "opaque colour drops alpha"
        );
        let mut buf = vec![0; r.output_buffer_size().unwrap()];
        r.next_frame(&mut buf).unwrap();
        assert_eq!(buf[..3], [188, 0, 255]);
    }

    #[test]
    fn deterministic_bytes() {
        let (b, o) = baked(Type::Vec3, &[&[0.1, 0.2], &[0.3, 0.4], &[0.5, 0.6]]);
        for f in [Format::Png, Format::Exr] {
            assert_eq!(
                encode(&b, &o, f, None).unwrap(),
                encode(&b, &o, f, None).unwrap()
            );
        }
        assert!(encode(&b, &o, Format::Exr, Some(16)).is_ok());
        assert!(encode(&b, &o, Format::Png, Some(32)).is_err());
    }
}
