//! Colour conversions (#98): the formulas behind the colour constructors
//! (`srgb`, `rgb8`, `hsv`, `hsl`, `gray`, `hex`), as plain functions. The
//! builtins lower the same formulas to IR ([`crate::builtins`]), and the
//! editor's colour picker uses these to read a constructor call and write it
//! back in its own form, so the two agree.
//!
//! - Colours are sRGB-encoded components in `0..=1` unless named `linear`.
//! - Hue is in **turns**: `0..1` goes once round the wheel (red, yellow,
//!   green, cyan, blue, magenta) and wraps, like the language's other `0..1`
//!   conventions.
//! - HSV and HSL are defined on sRGB-encoded values, as in colour pickers and
//!   CSS; the constructors then decode to linear.

/// sRGB-encoded component → linear (the IEC 61966-2-1 curve).
pub fn srgb_decode(c: f64) -> f64 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).max(0.0).powf(2.4)
    }
}

/// Linear component → sRGB-encoded.
pub fn srgb_encode(c: f64) -> f64 {
    if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.max(0.0).powf(1.0 / 2.4) - 0.055
    }
}

/// The fully saturated colour of hue `h` (turns): each channel is
/// `clamp(|fract(h + k) · 6 − 3| − 1, 0, 1)` with `k` = 0, 2/3, 1/3.
pub fn hue_rgb(h: f64) -> [f64; 3] {
    [0.0, 2.0 / 3.0, 1.0 / 3.0].map(|k| {
        let x = h + k;
        let f = x - x.floor();
        ((f * 6.0 - 3.0).abs() - 1.0).clamp(0.0, 1.0)
    })
}

/// HSV (hue in turns) → sRGB-encoded RGB: `v · mix(1, hue, s)`.
pub fn hsv_to_srgb([h, s, v]: [f64; 3]) -> [f64; 3] {
    hue_rgb(h).map(|c| v * (1.0 + (c - 1.0) * s))
}

/// HSL (hue in turns) → sRGB-encoded RGB: `l + s · (hue − ½) · (1 − |2l − 1|)`.
pub fn hsl_to_srgb([h, s, l]: [f64; 3]) -> [f64; 3] {
    let chroma = 1.0 - (2.0 * l - 1.0).abs();
    hue_rgb(h).map(|c| l + s * (c - 0.5) * chroma)
}

/// The hue (turns, `0..1`) of sRGB-encoded RGB, and its max and min
/// component; 0 for a grey.
fn hue_of([r, g, b]: [f64; 3]) -> (f64, f64, f64) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let h = if d <= 0.0 {
        0.0
    } else if max == r {
        ((g - b) / d).rem_euclid(6.0) / 6.0
    } else if max == g {
        ((b - r) / d + 2.0) / 6.0
    } else {
        ((r - g) / d + 4.0) / 6.0
    };
    (h, max, min)
}

/// sRGB-encoded RGB → HSV (hue in turns). A grey has hue 0 and saturation 0;
/// black has saturation 0.
pub fn srgb_to_hsv(rgb: [f64; 3]) -> [f64; 3] {
    let (h, max, min) = hue_of(rgb);
    let s = if max <= 0.0 { 0.0 } else { (max - min) / max };
    [h, s, max]
}

/// sRGB-encoded RGB → HSL (hue in turns). A grey has hue 0 and saturation 0.
pub fn srgb_to_hsl(rgb: [f64; 3]) -> [f64; 3] {
    let (h, max, min) = hue_of(rgb);
    let l = (max + min) / 2.0;
    let d = max - min;
    let s = if d <= 0.0 {
        0.0
    } else {
        d / (1.0 - (2.0 * l - 1.0).abs())
    };
    [h, s, l]
}

/// The colour constructors and how each reads its arguments (#98).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ctor {
    /// `rgb` / `rgba`: linear floats.
    Rgb,
    /// `srgb` / `srgba`: sRGB-encoded floats.
    Srgb,
    /// `rgb8` / `rgba8`: sRGB 8-bit ints, alpha `a / 255`.
    Rgb8,
    /// `hsv` / `hsva`: hue in turns, saturation, value.
    Hsv,
    /// `hsl` / `hsla`: hue in turns, saturation, lightness.
    Hsl,
    /// `gray` / `graya`: one sRGB-encoded grey level.
    Gray,
    /// `hex("#…")`: a colour literal as a string.
    Hex,
}

/// Every colour constructor's name: its kind and whether it takes alpha.
pub const CTORS: [(&str, Ctor, bool); 13] = [
    ("rgb", Ctor::Rgb, false),
    ("rgba", Ctor::Rgb, true),
    ("srgb", Ctor::Srgb, false),
    ("srgba", Ctor::Srgb, true),
    ("rgb8", Ctor::Rgb8, false),
    ("rgba8", Ctor::Rgb8, true),
    ("hsv", Ctor::Hsv, false),
    ("hsva", Ctor::Hsv, true),
    ("hsl", Ctor::Hsl, false),
    ("hsla", Ctor::Hsl, true),
    ("gray", Ctor::Gray, false),
    ("graya", Ctor::Gray, true),
    ("hex", Ctor::Hex, false),
];

/// The constructor called `name`, and whether it takes alpha.
pub fn ctor(name: &str) -> Option<(Ctor, bool)> {
    CTORS
        .iter()
        .find(|(n, ..)| *n == name)
        .map(|&(_, c, a)| (c, a))
}

impl Ctor {
    /// The names of its colour arguments (alpha, when taken, is `a` after
    /// them). `hex` takes a string instead.
    pub fn params(self) -> &'static [&'static str] {
        match self {
            Ctor::Rgb | Ctor::Srgb | Ctor::Rgb8 => &["r", "g", "b"],
            Ctor::Hsv => &["h", "s", "v"],
            Ctor::Hsl => &["h", "s", "l"],
            Ctor::Gray => &["v"],
            Ctor::Hex => &["text"],
        }
    }

    /// The constructor's name, with or without alpha.
    pub fn name(self, alpha: bool) -> &'static str {
        CTORS
            .iter()
            .find(|&&(_, c, a)| c == self && (a == alpha || c == Ctor::Hex))
            .map_or("rgb", |(n, ..)| n)
    }

    /// The sRGB-encoded RGB of colour arguments `args` (as many as
    /// [`Ctor::params`]; not for `hex`).
    pub fn to_srgb(self, args: &[f64]) -> [f64; 3] {
        let at = |i: usize| args.get(i).copied().unwrap_or(0.0);
        match self {
            Ctor::Rgb => [at(0), at(1), at(2)].map(srgb_encode),
            Ctor::Srgb | Ctor::Hex => [at(0), at(1), at(2)],
            Ctor::Rgb8 => [at(0), at(1), at(2)].map(|c| c / 255.0),
            Ctor::Hsv => hsv_to_srgb([at(0), at(1), at(2)]),
            Ctor::Hsl => hsl_to_srgb([at(0), at(1), at(2)]),
            Ctor::Gray => [at(0); 3],
        }
    }

    /// The linear RGB of colour arguments `args`: what the builtin computes.
    pub fn to_linear(self, args: &[f64]) -> [f64; 3] {
        match self {
            Ctor::Rgb => {
                let at = |i: usize| args.get(i).copied().unwrap_or(0.0);
                [at(0), at(1), at(2)]
            }
            _ => self.to_srgb(args).map(srgb_decode),
        }
    }

    /// The colour arguments that make sRGB-encoded `rgb`, the inverse of
    /// [`Ctor::to_srgb`]. A grey keeps hue and saturation from `kept`
    /// (the call's old arguments), and black its saturation too, so the
    /// picker does not lose them.
    pub fn from_srgb(self, rgb: [f64; 3], kept: &[f64]) -> Vec<f64> {
        let keep = |i: usize, v: f64| kept.get(i).copied().unwrap_or(v);
        match self {
            Ctor::Rgb => rgb.map(srgb_decode).to_vec(),
            Ctor::Srgb | Ctor::Hex => rgb.to_vec(),
            Ctor::Rgb8 => rgb.map(|c| (c * 255.0).round()).to_vec(),
            Ctor::Hsv => {
                let [h, s, v] = srgb_to_hsv(rgb);
                let s = if v <= 0.0 { keep(1, s) } else { s };
                let h = if s <= 0.0 || v <= 0.0 { keep(0, h) } else { h };
                vec![h, s, v]
            }
            Ctor::Hsl => {
                let [h, s, l] = srgb_to_hsl(rgb);
                let grey = s <= 0.0;
                let s = if l <= 0.0 || l >= 1.0 { keep(1, s) } else { s };
                let h = if grey || l <= 0.0 || l >= 1.0 {
                    keep(0, h)
                } else {
                    h
                };
                vec![h, s, l]
            }
            Ctor::Gray => vec![(rgb[0] + rgb[1] + rgb[2]) / 3.0],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: &[f64], b: &[f64]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-9)
    }

    #[test]
    fn known_values() {
        // The primaries and secondaries round the wheel.
        let wheel = [
            (0.0, [1.0, 0.0, 0.0]),
            (1.0 / 6.0, [1.0, 1.0, 0.0]),
            (2.0 / 6.0, [0.0, 1.0, 0.0]),
            (3.0 / 6.0, [0.0, 1.0, 1.0]),
            (4.0 / 6.0, [0.0, 0.0, 1.0]),
            (5.0 / 6.0, [1.0, 0.0, 1.0]),
            (1.0, [1.0, 0.0, 0.0]),
            (-1.0 / 6.0, [1.0, 0.0, 1.0]),
        ];
        for (h, rgb) in wheel {
            assert!(close(&hsv_to_srgb([h, 1.0, 1.0]), &rgb), "hsv {h}");
            assert!(close(&hsl_to_srgb([h, 1.0, 0.5]), &rgb), "hsl {h}");
        }
        // CSS: hsl(30deg, 100%, 50%) = #ff8000; hsv(0, 0, 0.5) is grey.
        let o = hsl_to_srgb([30.0 / 360.0, 1.0, 0.5]);
        assert!(close(&o, &[1.0, 0.5, 0.0]), "{o:?}");
        assert!(close(&hsv_to_srgb([0.3, 0.0, 0.5]), &[0.5; 3]));
        assert!(close(&hsl_to_srgb([0.3, 0.7, 1.0]), &[1.0; 3]));
        // The sRGB curve: its ends and its middle grey.
        assert_eq!(srgb_decode(0.0), 0.0);
        assert!((srgb_decode(1.0) - 1.0).abs() < 1e-12);
        assert!((srgb_decode(0.5) - 0.214_041).abs() < 1e-6);
        for c in [0.0, 0.01, 0.04045, 0.2, 0.5, 0.9, 1.0] {
            // The standard curve's two pieces meet within 1e-7 at the knee.
            assert!((srgb_encode(srgb_decode(c)) - c).abs() < 1e-6, "{c}");
        }
        // rgb8(255, 136, 0) is #ff8800.
        let lin = Ctor::Rgb8.to_linear(&[255.0, 136.0, 0.0]);
        let want = [1.0, 136.0 / 255.0, 0.0].map(srgb_decode);
        assert!(close(&lin, &want));
    }

    #[test]
    fn every_byte_colour_round_trips() {
        // What the picker relies on: bytes → arguments → bytes is exact for
        // every constructor, at the 4 decimals the editor writes.
        let round4 = |x: f64| (x * 1e4).round() / 1e4;
        for r in (0..=255).step_by(15) {
            for g in (0..=255).step_by(17) {
                for b in [0, 1, 7, 128, 254, 255] {
                    let rgb = [r, g, b].map(|c| c as f64 / 255.0);
                    for c in [Ctor::Rgb, Ctor::Srgb, Ctor::Rgb8, Ctor::Hsv, Ctor::Hsl] {
                        let args: Vec<f64> =
                            c.from_srgb(rgb, &[]).into_iter().map(round4).collect();
                        let back = c.to_srgb(&args).map(|x| (x * 255.0).round() as i32);
                        assert_eq!(back, [r, g, b], "{c:?} {args:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn greys_keep_hue() {
        // A grey (or black) keeps the hue and saturation it had.
        assert_eq!(
            Ctor::Hsv.from_srgb([0.5; 3], &[0.3, 0.8, 0.9]),
            [0.3, 0.0, 0.5]
        );
        assert_eq!(
            Ctor::Hsv.from_srgb([0.0; 3], &[0.3, 0.8, 0.9]),
            [0.3, 0.8, 0.0]
        );
        assert_eq!(
            Ctor::Hsl.from_srgb([1.0; 3], &[0.6, 0.4, 0.5]),
            [0.6, 0.4, 1.0]
        );
        assert_eq!(ctor("hsva"), Some((Ctor::Hsv, true)));
        assert_eq!(Ctor::Rgb8.name(true), "rgba8");
        assert_eq!(Ctor::Hex.name(true), "hex");
    }
}
