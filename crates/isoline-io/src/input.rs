//! Input side: decoding image files for `image("x.png")` (docs/design/compiler.md)
//! and a caching file loader for the compiler.
//!
//! Every image becomes four planes of linear `f32` (R, G, B, A): greyscale
//! is copied to R, G and B, a missing alpha is 1. PNG (8 or 16 bits per
//! channel, any colour type; palettes and low bit depths are expanded) is
//! normalised to `[0, 1]`; EXR (half or float) keeps its values. The colour
//! space is applied here, once, on the host, so every backend reads the same
//! numbers.
//!
//! **Colour space.** `srgb` decodes R, G and B with the sRGB transfer
//! function, `linear` keeps them. With neither asked for, a PNG is `srgb`
//! when it is a colour image or carries an `sRGB` or `iCCP` chunk and
//! `linear` when it is greyscale without one (how isoline writes its own
//! colour and float outputs, so they read back as written), and an EXR is
//! `linear`.

use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use isoline_core::{ColorSpace, ImageData, ImageLoader};

/// A decoded file, before the colour space is applied.
#[derive(Clone, Debug, PartialEq)]
pub struct Decoded {
    pub width: u32,
    pub height: u32,
    /// R, G, B, A planes.
    pub data: Vec<f32>,
    /// The colour space the file implies (see the module docs).
    pub native: ColorSpace,
}

/// sRGB → linear transfer function (the inverse of
/// [`crate::encode::linear_to_srgb`]).
pub fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.040_45 {
        c / 12.92
    } else {
        libm::powf((c + 0.055) / 1.055, 2.4)
    }
}

/// FNV-1a 64 (stable across platforms), as the CLI's build stamps use.
fn fnv(bytes: &[u8], seed: u64) -> u64 {
    let mut h = seed;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// The content hash of an image input: the file's bytes, then the colour
/// space it is decoded with.
pub fn content_hash(bytes: &[u8], space: ColorSpace) -> u64 {
    let h = fnv(bytes, 0xcbf2_9ce4_8422_2325);
    fnv(space.name().as_bytes(), h)
}

fn is_exr(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0x76, 0x2f, 0x31, 0x01])
}

fn is_png(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
}

/// Decode PNG or EXR bytes (recognised by their signature, not the file
/// name).
pub fn decode(bytes: &[u8]) -> Result<Decoded, String> {
    if is_png(bytes) {
        decode_png(bytes)
    } else if is_exr(bytes) {
        decode_exr(bytes)
    } else {
        Err("not a PNG or EXR file".into())
    }
}

fn decode_png(bytes: &[u8]) -> Result<Decoded, String> {
    let mut dec = png::Decoder::new(Cursor::new(bytes));
    dec.set_transformations(png::Transformations::EXPAND);
    let mut reader = dec.read_info().map_err(|e| format!("png: {e}"))?;
    let info = reader.info();
    let tagged = info.srgb.is_some() || info.icc_profile.is_some();
    let size = reader
        .output_buffer_size()
        .ok_or("png: the image is too large")?;
    let mut buf = vec![0u8; size];
    let out = reader
        .next_frame(&mut buf)
        .map_err(|e| format!("png: {e}"))?;
    let (w, h) = (out.width, out.height);
    if w == 0 || h == 0 {
        return Err("png: the image is empty".into());
    }
    let n = w as usize * h as usize;
    let (channels, grey) = match out.color_type {
        png::ColorType::Grayscale => (1, true),
        png::ColorType::GrayscaleAlpha => (2, true),
        png::ColorType::Rgb => (3, false),
        png::ColorType::Rgba => (4, false),
        png::ColorType::Indexed => return Err("png: palette was not expanded".into()),
    };
    let wide = out.bit_depth == png::BitDepth::Sixteen;
    let line = out.line_size;
    let sample = |x: usize, y: usize, c: usize| -> f32 {
        let i = y * line + x * channels * if wide { 2 } else { 1 };
        if wide {
            let k = i + 2 * c;
            f32::from(u16::from_be_bytes([buf[k], buf[k + 1]])) / 65535.0
        } else {
            f32::from(buf[i + c]) / 255.0
        }
    };
    let mut data = vec![0f32; 4 * n];
    for y in 0..h as usize {
        for x in 0..w as usize {
            let p = y * w as usize + x;
            let (rgb, a) = match channels {
                1 => ([sample(x, y, 0); 3], 1.0),
                2 => ([sample(x, y, 0); 3], sample(x, y, 1)),
                3 => ([sample(x, y, 0), sample(x, y, 1), sample(x, y, 2)], 1.0),
                _ => (
                    [sample(x, y, 0), sample(x, y, 1), sample(x, y, 2)],
                    sample(x, y, 3),
                ),
            };
            for c in 0..3 {
                data[c * n + p] = rgb[c];
            }
            data[3 * n + p] = a;
        }
    }
    Ok(Decoded {
        width: w,
        height: h,
        data,
        native: if grey && !tagged {
            ColorSpace::Linear
        } else {
            ColorSpace::Srgb
        },
    })
}

fn decode_exr(bytes: &[u8]) -> Result<Decoded, String> {
    use exr::prelude::*;
    let image = read()
        .no_deep_data()
        .largest_resolution_level()
        .all_channels()
        .first_valid_layer()
        .all_attributes()
        .non_parallel()
        .from_buffered(Cursor::new(bytes))
        .map_err(|e| format!("exr: {e}"))?;
    let layer = &image.layer_data;
    let (w, h) = (layer.size.width(), layer.size.height());
    if w == 0 || h == 0 {
        return Err("exr: the image is empty".into());
    }
    let n = w * h;
    let list = &layer.channel_data.list;
    let plane = |name: &str| -> Option<Vec<f32>> {
        list.iter()
            .find(|c| c.name.eq_case_insensitive(name))
            .map(|c| c.sample_data.values_as_f32().collect())
    };
    let (r, g, b) = if let Some(r) = plane("R") {
        let zero = || vec![0.0; n];
        (
            r,
            plane("G").unwrap_or_else(zero),
            plane("B").unwrap_or_else(zero),
        )
    } else if let Some(y) = plane("Y")
        .or_else(|| (list.len() == 1).then(|| list[0].sample_data.values_as_f32().collect()))
    {
        (y.clone(), y.clone(), y)
    } else {
        return Err("exr: no R, G, B or Y channel".into());
    };
    let a = plane("A").unwrap_or_else(|| vec![1.0; n]);
    let mut data = Vec::with_capacity(4 * n);
    for p in [r, g, b, a] {
        data.extend(p);
    }
    Ok(Decoded {
        width: w as u32,
        height: h as u32,
        data,
        native: ColorSpace::Linear,
    })
}

/// Decode `bytes` into an image input named `name`, in `space` (or the
/// file's own colour space for `None`).
pub fn image_from_bytes(
    name: &str,
    bytes: &[u8],
    space: Option<ColorSpace>,
) -> Result<ImageData, String> {
    let d = decode(bytes)?;
    let space = space.unwrap_or(d.native);
    let mut data = d.data;
    if space == ColorSpace::Srgb {
        let n = d.width as usize * d.height as usize;
        for v in &mut data[..3 * n] {
            *v = srgb_to_linear(*v);
        }
    }
    let hash = content_hash(bytes, space);
    Ok(ImageData::new(name, d.width, d.height, data, hash))
}

/// What a cached image was read from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    pub modified: Option<SystemTime>,
    pub len: u64,
}

impl FileStamp {
    /// The stamp of the file at `path` now (`None` if it cannot be read).
    pub fn of(path: &Path) -> Option<FileStamp> {
        let m = std::fs::metadata(path).ok()?;
        Some(FileStamp {
            modified: m.modified().ok(),
            len: m.len(),
        })
    }
}

/// Loads image inputs from disk for the compiler, caching each decoded file
/// by its path and colour space until its modification time or length
/// changes. So recompiling (every keystroke in the editor) does not decode
/// again, and a changed file is read afresh on the next compile.
#[derive(Default)]
pub struct FileLoader {
    cache: Mutex<HashMap<CacheKey, (FileStamp, Arc<ImageData>)>>,
}

/// A decoded file: its path and the colour space it was asked in.
type CacheKey = (PathBuf, Option<ColorSpace>);

impl FileLoader {
    pub fn new() -> FileLoader {
        FileLoader::default()
    }
}

impl ImageLoader for FileLoader {
    fn load(&self, path: &Path, space: Option<ColorSpace>) -> Result<Arc<ImageData>, String> {
        let key = (path.to_path_buf(), space);
        let stamp = match std::fs::metadata(path) {
            Ok(m) if m.is_dir() => return Err("this is a folder, not an image".into()),
            Ok(m) => FileStamp {
                modified: m.modified().ok(),
                len: m.len(),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err("no such file".into());
            }
            Err(e) => return Err(e.to_string()),
        };
        if let Some((s, img)) = self.cache.lock().unwrap().get(&key)
            && *s == stamp
        {
            return Ok(img.clone());
        }
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        let name = path.to_string_lossy();
        let img = Arc::new(image_from_bytes(&name, &bytes, space)?);
        self.cache.lock().unwrap().insert(key, (stamp, img.clone()));
        Ok(img)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use isoline_core::{Baked, BakedOutput, Type};

    fn png(color: png::ColorType, depth: png::BitDepth, w: u32, h: u32, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, w, h);
            enc.set_color(color);
            enc.set_depth(depth);
            let mut wr = enc.write_header().unwrap();
            wr.write_image_data(data).unwrap();
        }
        out
    }

    #[test]
    fn srgb_round_trips() {
        for k in 0..=255 {
            let v = k as f32 / 255.0;
            let back = crate::encode::linear_to_srgb(srgb_to_linear(v));
            assert!((back - v).abs() < 1e-5, "{v}");
        }
        assert_eq!(srgb_to_linear(0.0), 0.0);
        assert_eq!(srgb_to_linear(1.0), 1.0);
    }

    #[test]
    fn decodes_png_colour_types() {
        // 8-bit greyscale: copied to RGB, opaque, linear by default.
        let g = image_from_bytes(
            "g",
            &png(
                png::ColorType::Grayscale,
                png::BitDepth::Eight,
                2,
                1,
                &[0, 255],
            ),
            None,
        )
        .unwrap();
        assert_eq!(*g.data, vec![0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 1.0, 1.0]);
        // 16-bit greyscale + alpha.
        let ga = png(
            png::ColorType::GrayscaleAlpha,
            png::BitDepth::Sixteen,
            1,
            1,
            &[0x80, 0x00, 0xff, 0xff],
        );
        let ga = image_from_bytes("ga", &ga, None).unwrap();
        assert_eq!(ga.data[0], 32768.0 / 65535.0);
        assert_eq!(ga.data[3], 1.0);
        // 8-bit RGBA: sRGB by default, alpha stays linear.
        let px = [255, 128, 0, 64];
        let c = png(png::ColorType::Rgba, png::BitDepth::Eight, 1, 1, &px);
        let s = image_from_bytes("c", &c, None).unwrap();
        assert_eq!(s.data[0], 1.0);
        assert_eq!(s.data[1], srgb_to_linear(128.0 / 255.0));
        assert_eq!(s.data[3], 64.0 / 255.0);
        let l = image_from_bytes("c", &c, Some(ColorSpace::Linear)).unwrap();
        assert_eq!(l.data[1], 128.0 / 255.0);
        // The colour space is part of the content hash.
        assert_ne!(s.hash, l.hash);
        assert_eq!(
            s.hash,
            image_from_bytes("c", &c, Some(ColorSpace::Srgb))
                .unwrap()
                .hash
        );
    }

    #[test]
    fn reads_back_isoline_outputs() {
        // A float output written as 16-bit PNG and as 32-bit EXR reads back
        // as written (greyscale PNGs are linear by default).
        let mut baked = Baked {
            width: 3,
            height: 2,
            outputs: vec![BakedOutput {
                name: "h".into(),
                ty: Type::Float,
                first_channel: 0,
                channels: 1,
            }],
            data: vec![0.0, 0.25, 0.5, 0.75, 1.0, 0.125],
        };
        let exr = crate::encode::encode_exr(&baked, &baked.outputs[0], 32).unwrap();
        let img = image_from_bytes("h.exr", &exr, None).unwrap();
        assert_eq!((img.width, img.height), (3, 2));
        assert_eq!(&img.data[..6], &baked.data[..]);
        assert_eq!(&img.data[18..], &[1.0; 6]);
        let p = crate::encode::encode_png(&baked, &baked.outputs[0], 16).unwrap();
        let img = image_from_bytes("h.png", &p, None).unwrap();
        for (a, b) in img.data[..6].iter().zip(&baked.data) {
            assert!((a - b).abs() < 1e-4);
        }
        baked.data[0] = 7.5;
        let exr = crate::encode::encode_exr(&baked, &baked.outputs[0], 32).unwrap();
        // EXR keeps values outside [0, 1].
        assert_eq!(image_from_bytes("h", &exr, None).unwrap().data[0], 7.5);
    }

    #[test]
    fn rejects_other_files() {
        assert_eq!(
            image_from_bytes("x", b"GIF89a", None).unwrap_err(),
            "not a PNG or EXR file"
        );
        assert!(image_from_bytes("x", b"\x89PNG\r\n\x1a\nbroken", None).is_err());
    }

    #[test]
    fn file_loader_caches_until_the_file_changes() {
        let dir = std::env::temp_dir().join(format!("isoline-input-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.png");
        let loader = FileLoader::new();
        assert_eq!(loader.load(&f, None).unwrap_err(), "no such file");
        std::fs::write(
            &f,
            png(png::ColorType::Grayscale, png::BitDepth::Eight, 1, 1, &[10]),
        )
        .unwrap();
        let a = loader.load(&f, None).unwrap();
        assert!(Arc::ptr_eq(&a, &loader.load(&f, None).unwrap()));
        // A different length is a change, whatever the timestamp says.
        std::fs::write(
            &f,
            png(
                png::ColorType::Grayscale,
                png::BitDepth::Eight,
                2,
                1,
                &[10, 20],
            ),
        )
        .unwrap();
        let b = loader.load(&f, None).unwrap();
        assert_eq!(b.width, 2);
        assert_ne!(a.hash, b.hash);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
