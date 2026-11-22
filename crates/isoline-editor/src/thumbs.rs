//! Live preview thumbnails on `#[preview]` blocks (#14, DESIGN §5.7.1).
//!
//! The chosen output (`#[preview(name)]`, else the first, #33) of every
//! block marked `#[preview]` is lowered as an output
//! of one extra program, sharing the parse and check of the main compile
//! ([`isoline_lang::compile_with_extra_outputs`]), at [`SIZE`]². The preview
//! worker bakes it right after the main preview (throttled while a slider
//! drags), and the canvas draws each result under its node. The last good
//! thumbnails stay up through bake and compile errors.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use egui::{
    Color32, ColorImage, Context, CornerRadius, Id, Painter, Rect, Stroke, StrokeKind,
    TextureHandle, TextureId, TextureOptions, pos2, vec2,
};
use isoline_core::{Baked, BakedOutput};
use isoline_lang::{BlockInfo, Compiled, Extra, ExtraOutput, ExtraTarget, Options};

use crate::graph::Node;
use crate::theme::{NODE_BORDER, NODE_FILL};

/// Bake resolution of a thumbnail, in pixels per side.
pub const SIZE: u32 = 128;
/// Side of a thumbnail on the canvas at 100% zoom, in canvas units.
pub const SHOWN: f32 = 96.0;
/// Gap between a node and its thumbnail, in canvas units.
const GAP: f32 = 6.0;
/// While newer work waits, thumbnails re-bake at most this often.
pub const THROTTLE: Duration = Duration::from_millis(120);
/// The attribute that turns a thumbnail on.
pub const ATTR: &str = "preview";

/// Whether a block carries `#[preview]`.
pub fn wants(b: &BlockInfo) -> bool {
    b.attrs.iter().any(|(n, _)| n == ATTR)
}

/// Which output of `b` its thumbnail shows: the one `#[preview(name)]`
/// names, else the first. `None` without `#[preview]` or outputs.
pub fn output_index(b: &BlockInfo) -> Option<usize> {
    if !wants(b) || b.outputs.is_empty() {
        return None;
    }
    let named = b
        .preview_output
        .as_ref()
        .and_then(|name| b.outputs.iter().position(|o| &o.name == name));
    Some(named.unwrap_or(0))
}

/// The block outputs to thumbnail: the chosen output ([`output_index`]) of
/// every `#[preview]` block, named after the block in the thumbnail program.
pub fn select(blocks: &[BlockInfo]) -> Vec<ExtraOutput> {
    blocks
        .iter()
        .filter_map(|b| {
            Some(ExtraOutput {
                name: b.name.clone(),
                target: ExtraTarget::BlockOutput {
                    block: b.name.clone(),
                    output: b.outputs[output_index(b)?].name.clone(),
                },
            })
        })
        .collect()
}

/// Compile `text` for a `size`² preview, plus the thumbnail program.
pub fn compile(text: &str, size: u32) -> (Compiled, Option<Extra>) {
    let opts = Options {
        width: size,
        height: size,
        ..Options::default()
    };
    isoline_lang::compile_with_extra_outputs(text, &opts, (SIZE, SIZE), select)
}

/// Display pixels for a thumbnail, mapped exactly as the main preview maps
/// that type (greyscale float, `0.5 + d` sdf, sRGB colour, vec2 as RG), opaque.
pub fn rgba(baked: &Baked, o: &BakedOutput) -> Vec<u8> {
    let mut px = isoline_io::display_rgba8(baked, o);
    for p in px.as_chunks_mut::<4>().0 {
        p[3] = 255;
    }
    px
}

/// What the canvas needs to draw thumbnails, shared through the egui context
/// so the canvas stays independent of the app.
#[derive(Default)]
struct Shown {
    textures: HashMap<String, TextureId>,
    previewed: HashMap<String, usize>,
}

fn id() -> Id {
    Id::unique("isoline-thumbs")
}

/// Thumbnail state kept by the app.
#[derive(Default)]
pub struct Thumbs {
    textures: HashMap<String, TextureHandle>,
    /// Blocks marked `#[preview]` in the last text that parsed, with the
    /// index of the output each shows.
    previewed: HashMap<String, usize>,
    /// A finished bake waiting to be uploaded.
    pending: Option<Baked>,
    /// Time of the last thumbnail bake.
    pub elapsed: Option<Duration>,
    dirty: bool,
}

impl Thumbs {
    /// Track which blocks want a thumbnail. While the text has a parse error
    /// the last good set is kept, like the graph.
    pub fn sync(&mut self, parse_ok: bool, compiled: &Compiled) {
        if !parse_ok {
            return;
        }
        let now: HashMap<String, usize> = compiled
            .blocks
            .iter()
            .filter_map(|b| Some((b.name.clone(), output_index(b)?)))
            .collect();
        if now != self.previewed {
            if now.is_empty() {
                self.elapsed = None;
            }
            self.previewed = now;
            self.dirty = true;
        }
    }

    /// A finished thumbnail bake.
    pub fn receive(&mut self, baked: Baked, elapsed: Duration) {
        self.pending = Some(baked);
        self.elapsed = Some(elapsed);
    }

    /// Upload a pending bake and share the result with the canvas.
    pub fn upload(&mut self, ctx: &Context) {
        if let Some(baked) = self.pending.take() {
            let options = TextureOptions {
                magnification: egui::TextureFilter::Linear,
                minification: egui::TextureFilter::Linear,
                wrap_mode: egui::TextureWrapMode::ClampToEdge,
                mipmap_mode: None,
            };
            for o in &baked.outputs {
                let image = ColorImage::from_rgba_unmultiplied(
                    [baked.width as usize, baked.height as usize],
                    &rgba(&baked, o),
                );
                match self.textures.get_mut(&o.name) {
                    Some(t) => t.set(image, options),
                    None => {
                        let t = ctx.load_texture(format!("thumb-{}", o.name), image, options);
                        self.textures.insert(o.name.clone(), t);
                    }
                }
            }
            self.dirty = true;
        }
        if self.dirty {
            let shown = Shown {
                textures: self
                    .textures
                    .iter()
                    .map(|(k, t)| (k.clone(), t.id()))
                    .collect(),
                previewed: self.previewed.clone(),
            };
            ctx.data_mut(|d| d.insert_temp(id(), Arc::new(shown)));
            self.dirty = false;
        }
    }
}

fn shown(ctx: &Context) -> Option<Arc<Shown>> {
    ctx.data(|d| d.get_temp::<Arc<Shown>>(id()))
}

/// Whether node `n` currently shows a thumbnail (for its menu label).
pub fn is_previewed(ctx: &Context, n: &Node) -> bool {
    previewed_output(ctx, n).is_some()
}

/// The index of the output node `n`'s thumbnail shows, if it has one.
pub fn previewed_output(ctx: &Context, n: &Node) -> Option<usize> {
    // A collapsed node is drawn as its header only (#17).
    if !n.is_block() || n.collapsed {
        return None;
    }
    shown(ctx)?.previewed.get(&n.name).copied()
}

/// Where the thumbnail of a node drawn at screen rect `r` goes, at zoom `z`:
/// centred under the node.
pub fn rect_under(r: Rect, z: f32) -> Rect {
    let side = SHOWN * z;
    Rect::from_min_size(
        pos2(r.center().x - side * 0.5, r.bottom() + GAP * z),
        vec2(side, side),
    )
}

/// Draw node `n`'s thumbnail under its screen rect `r`, if it has one and is
/// not collapsed (#17): the last good bake, or an empty frame until the
/// first arrives.
pub fn draw(ctx: &Context, painter: &Painter, n: &Node, r: Rect, z: f32) {
    let Some(s) = shown(ctx) else { return };
    if !n.is_block() || n.collapsed || !s.previewed.contains_key(&n.name) {
        return;
    }
    let t = rect_under(r, z);
    if !painter.clip_rect().intersects(t) {
        return;
    }
    let radius = CornerRadius::same((3.0 * z).clamp(1.0, 255.0) as u8);
    painter.rect_filled(t, radius, NODE_FILL);
    if let Some(&tex) = s.textures.get(&n.name) {
        painter.image(
            tex,
            t,
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            Color32::WHITE,
        );
    }
    painter.rect_stroke(
        t,
        radius,
        Stroke::new(1.0, NODE_BORDER),
        StrokeKind::Outside,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use isoline_core::Type;

    const SRC: &str = include_str!("../../../examples/bricks_blocks.isoline");

    fn block_output(block: &str, output: &str) -> ExtraTarget {
        ExtraTarget::BlockOutput {
            block: block.into(),
            output: output.into(),
        }
    }

    #[test]
    fn selects_the_first_output_of_preview_blocks_only() {
        let (c, extra) = compile(SRC, 64);
        assert!(!c.has_errors());
        assert_eq!(
            select(&c.blocks),
            [ExtraOutput {
                name: "mask".into(),
                target: ExtraTarget::BlockOutput {
                    block: "mask".into(),
                    output: "m".into(),
                },
            }]
        );
        let extra = extra.expect("a thumbnail program");
        assert_eq!(extra.program.outputs.len(), 1);
        assert_eq!(extra.program.outputs[0].name, "mask");
        assert_eq!(extra.program.outputs[0].ty, Type::Float);
        // The main program is the plain compile's.
        let plain = isoline_lang::compile(
            SRC,
            &Options {
                width: 64,
                height: 64,
                ..Options::default()
            },
        );
        assert_eq!(c.program, plain.program);

        // A multi-output block shows its first output.
        let src = "#[preview]\nblock two() -> (lo: float, dir: vec2) {\n    (lo: uv.x, dir: uv)\n}\nout o = two.lo\n";
        let (c, extra) = compile(src, 16);
        assert!(!c.has_errors(), "{:?}", c.diagnostics);
        assert_eq!(select(&c.blocks)[0].target, block_output("two", "lo"));
        assert_eq!(extra.unwrap().program.outputs[0].ty, Type::Float);

        // `#[preview(dir)]` shows that output instead.
        let named = src.replace("#[preview]", "#[preview(dir)]");
        let (c, extra) = compile(&named, 16);
        assert!(!c.has_errors(), "{:?}", c.diagnostics);
        assert_eq!(select(&c.blocks)[0].target, block_output("two", "dir"));
        assert_eq!(extra.unwrap().program.outputs[0].ty, Type::Vec2);

        // No `#[preview]`: no thumbnail program.
        let off = SRC.replace(", preview]", "]");
        let (c, extra) = compile(&off, 16);
        assert!(!c.has_errors() && extra.is_none());
    }

    #[test]
    fn the_named_output_is_previewed() {
        let index = |attrs: &str| {
            let src = format!(
                "{attrs}block t() -> (a: float, b: float, c: float) {{
    (a: 1, b: 2, c: 3)
}}
out o = t.a
"
            );
            let c = isoline_lang::compile(&src, &Options::default());
            output_index(&c.blocks[0])
        };
        assert_eq!(index(""), None);
        assert_eq!(
            index(
                "#[preview]
"
            ),
            Some(0)
        );
        assert_eq!(
            index(
                "#[preview(a)]
"
            ),
            Some(0)
        );
        assert_eq!(
            index(
                "#[preview(c)]
"
            ),
            Some(2)
        );
        assert_eq!(
            index(
                "#[pos(0, 0), preview(b)]
"
            ),
            Some(1)
        );
        // An unknown or malformed argument (W0006) falls back to the first.
        assert_eq!(
            index(
                "#[preview(z)]
"
            ),
            Some(0)
        );
        assert_eq!(
            index(
                "#[preview(\"c\")]
"
            ),
            Some(0)
        );
        // The last one wins (W0007).
        assert_eq!(
            index(
                "#[preview(c)]
#[preview(b)]
"
            ),
            Some(1)
        );
    }

    #[test]
    fn thumbnail_bakes_match_the_block_output() {
        let (_, extra) = compile(SRC, 64);
        let thumb = isoline_cpu::bake(&extra.unwrap().program, 16, 16);
        let flat = format!("{SRC}\nout probe = mask\n");
        let c = isoline_lang::compile(
            &flat,
            &Options {
                width: SIZE,
                height: SIZE,
                ..Options::default()
            },
        );
        let full = isoline_cpu::bake(&c.program.unwrap(), 16, 16);
        assert_eq!(
            thumb.output_planes(thumb.output("mask").unwrap()),
            full.output_planes(full.output("probe").unwrap())
        );
    }

    /// One pixel of a 1×1 bake of `ty` with channel values `v`.
    fn pixel(ty: Type, v: &[f32]) -> [u8; 4] {
        let baked = Baked {
            width: 1,
            height: 1,
            outputs: vec![BakedOutput {
                name: "x".into(),
                ty,
                first_channel: 0,
                channels: v.len(),
            }],
            data: v.to_vec(),
        };
        rgba(&baked, &baked.outputs[0]).try_into().unwrap()
    }

    #[test]
    fn values_map_like_the_main_preview() {
        // float: greyscale, clamped.
        assert_eq!(pixel(Type::Float, &[0.0]), [0, 0, 0, 255]);
        assert_eq!(pixel(Type::Float, &[1.0]), [255, 255, 255, 255]);
        assert_eq!(pixel(Type::Float, &[0.5]), [128, 128, 128, 255]);
        assert_eq!(pixel(Type::Float, &[2.0]), [255, 255, 255, 255]);
        // sdf: 0.5 + d, so the edge is mid-grey, inside darker.
        assert_eq!(pixel(Type::Sdf, &[0.0]), [128, 128, 128, 255]);
        assert_eq!(pixel(Type::Sdf, &[-0.5]), [0, 0, 0, 255]);
        assert_eq!(pixel(Type::Sdf, &[0.25]), [191, 191, 191, 255]);
        // vec2: RG, blue 0.
        assert_eq!(pixel(Type::Vec2, &[1.0, 0.0]), [255, 0, 0, 255]);
        // vec3: as is.
        assert_eq!(pixel(Type::Vec3, &[0.0, 1.0, 0.0]), [0, 255, 0, 255]);
        // colour: linear to sRGB, alpha made opaque.
        assert_eq!(
            pixel(Type::Color, &[0.5, 0.0, 1.0, 0.25]),
            [188, 0, 255, 255]
        );
        // The same bytes the main preview gets, apart from alpha.
        let baked = Baked {
            width: 1,
            height: 1,
            outputs: vec![BakedOutput {
                name: "x".into(),
                ty: Type::Color,
                first_channel: 0,
                channels: 4,
            }],
            data: vec![0.2, 0.4, 0.6, 1.0],
        };
        let main = isoline_io::display_rgba8(&baked, &baked.outputs[0]);
        assert_eq!(rgba(&baked, &baked.outputs[0])[..3], main[..3]);
    }

    #[test]
    fn thumbnails_sit_centred_under_the_node() {
        let r = Rect::from_min_size(pos2(100.0, 50.0), vec2(200.0, 70.0));
        let t = rect_under(r, 1.0);
        assert_eq!(t.size(), vec2(SHOWN, SHOWN));
        assert_eq!(t.center().x, r.center().x);
        assert_eq!(t.top(), r.bottom() + GAP);
        let t = rect_under(r, 0.5);
        assert_eq!(t.size(), vec2(SHOWN * 0.5, SHOWN * 0.5));
    }
}
