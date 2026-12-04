//! Live preview thumbnails on `#[preview]` nodes (#14, #86, docs/reference/language.md).
//!
//! The chosen output (`#[preview(name)]`, else the first, #33) of every
//! block marked `#[preview]`, and the value of every plain `let`, vector or
//! colour param and `out` marked `#[preview]` (#86), is lowered as an output
//! of one extra program, sharing the parse and check of the main compile
//! ([`isoline_lang::compile_with_extra_outputs`]), at [`size_for`] the
//! preview's size: [`SIZE`] on the longer side, so a 2:1 preview has 2:1
//! thumbnails (#148), drawn letterboxed in a square frame. The preview
//! worker bakes it right after the main preview (throttled while a slider
//! drags), and the canvas draws each result under its node. The last good
//! thumbnails stay up through bake and compile errors.
//!
//! A global switch hides every thumbnail (#86, a view setting kept with the
//! pane sizes, not written to the text). While it is off nothing is baked.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use egui::{
    Color32, ColorImage, Context, CornerRadius, Id, Painter, Rect, Stroke, StrokeKind,
    TextureHandle, TextureId, TextureOptions, epaint::RectShape, pos2, vec2,
};
use isoline_core::{Baked, BakedOutput};
use isoline_lang::ast::{File, StmtKind};
use isoline_lang::{BlockInfo, Compiled, Extra, ExtraOutput, ExtraTarget, Options};

use crate::graph::Node;
use crate::theme::{NODE_BORDER, NODE_FILL};

/// Bake resolution of a thumbnail, in pixels on its longer side.
pub const SIZE: u32 = 128;
/// Side of a thumbnail on the canvas at 100% zoom, in canvas units.
pub const SHOWN: f32 = 96.0;
/// Gap between a node and its thumbnail, in canvas units.
const GAP: f32 = 6.0;
/// While newer work waits, thumbnails re-bake at most this often.
pub const THROTTLE: Duration = Duration::from_millis(120);
/// The attribute that turns a thumbnail on.
pub const ATTR: &str = "preview";
/// The storage key the "all previews hidden" view setting is kept under,
/// next to the pane sizes (#48, #86).
pub const STORAGE_KEY: &str = "isoline-thumbs";

/// The stored text of the "all previews hidden" setting.
pub fn encode(hidden: bool) -> String {
    if hidden { "hidden" } else { "shown" }.into()
}

/// The setting read back: hidden only if stored so; anything else shows.
pub fn decode(s: &str) -> bool {
    s.trim() == "hidden"
}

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

/// The name of the thumbnail of item `name` of kind `kind` in the thumbnail
/// program and the texture table: the item's name, or `out:NAME` for an out
/// (outs have names of their own, which may also name a `let`).
pub fn key(kind: StmtKind, name: &str) -> String {
    if kind == StmtKind::Out {
        format!("out:{name}")
    } else {
        name.to_string()
    }
}

/// The thumbnail name of node `n` ([`key`]), if its kind can have one:
/// a block, a plain `let`, a param or an out (#86).
pub fn node_key(n: &Node) -> Option<String> {
    match n.kind? {
        k
        @ (StmtKind::Block | StmtKind::Let | StmtKind::Pass | StmtKind::Param | StmtKind::Out) => {
            Some(key(k, &n.name))
        }
        _ => None,
    }
}

/// Whether a param of type `ty` can show a thumbnail: a vector or a colour
/// (a scalar param is one flat value).
pub fn param_shows(ty: isoline_core::Type) -> bool {
    !ty.is_scalar()
}

/// The plain `let`s, params and outs of `file` marked `#[preview]` (#86),
/// with their thumbnail names.
pub fn marked(file: &File) -> Vec<(String, ExtraTarget)> {
    file.stmts
        .iter()
        .filter(|s| s.attr(ATTR).is_some())
        .filter_map(|s| {
            let name = s.name.name.clone();
            let target = match s.kind {
                // A pass shows its texture, sampled at the thumbnail size.
                StmtKind::Let | StmtKind::Pass => ExtraTarget::Let(name.clone()),
                StmtKind::Param => ExtraTarget::Param(name.clone()),
                StmtKind::Out => ExtraTarget::Out(name.clone()),
                _ => return None,
            };
            Some((key(s.kind, &name), target))
        })
        .collect()
}

/// The bake size of the thumbnails of a `(W, H)` preview: the preview's
/// aspect, with [`SIZE`] pixels on the longer side (at least one on the
/// shorter).
pub fn size_for((w, h): (u32, u32)) -> (u32, u32) {
    let (w, h) = (w.max(1), h.max(1));
    let short = |a: u32, b: u32| {
        ((u64::from(SIZE) * u64::from(a) + u64::from(b) / 2) / u64::from(b)).max(1) as u32
    };
    if w >= h {
        (SIZE, short(h, w))
    } else {
        (short(w, h), SIZE)
    }
}

/// Where an image of aspect `w:h` goes in the frame `r`: as large as fits,
/// centred, so a non-square picture is letterboxed, never stretched (#148).
pub fn fit(r: Rect, (w, h): (u32, u32)) -> Rect {
    let a = w.max(1) as f32 / h.max(1) as f32;
    let size = if r.width() / r.height().max(f32::MIN_POSITIVE) > a {
        vec2(r.height() * a, r.height())
    } else {
        vec2(r.width(), r.width() / a)
    };
    Rect::from_center_size(r.center(), size)
}

/// Compile `text` for a `size` (W, H) preview, plus the thumbnail program of
/// every item marked `#[preview]` ([`select`], [`marked`]); with `on` false
/// (thumbnails hidden, #86) there is no thumbnail program, so nothing is
/// baked. `images` says where `image()` reads files from (the graph's
/// folder); thumbnails of values that read an image show it (#70).
pub fn compile(
    text: &str,
    size: (u32, u32),
    on: bool,
    images: isoline_lang::Images,
) -> (Compiled, Option<Extra>) {
    let opts = Options {
        width: size.0,
        height: size.1,
        images,
        ..Options::default()
    };
    // Only a text that mentions the attribute needs the extra parse.
    let items = if on && text.contains(ATTR) {
        marked(&isoline_lang::parser::parse(text).file)
    } else {
        Vec::new()
    };
    isoline_lang::compile_with_extra_outputs(text, &opts, size_for(size), |blocks| {
        if !on {
            return Vec::new();
        }
        let mut all = select(blocks);
        all.extend(
            items
                .into_iter()
                .map(|(name, target)| ExtraOutput { name, target }),
        );
        all
    })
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
    /// Every node marked `#[preview]`, by [`key`], with the index of the
    /// output it shows (0 for a plain node).
    previewed: HashMap<String, usize>,
    /// All thumbnails hidden (#86): none is drawn.
    hidden: bool,
    /// The size of the last thumbnail bake, for its aspect.
    size: (u32, u32),
}

fn id() -> Id {
    Id::unique("isoline-thumbs")
}

/// The nodes of `compiled` that want a thumbnail, by [`key`], with the
/// index of the output each shows: the `#[preview]` blocks ([`output_index`])
/// and the plain `let`s, vector or colour params and outs marked
/// `#[preview]` (#86).
pub fn wanted(compiled: &Compiled) -> HashMap<String, usize> {
    let mut now: HashMap<String, usize> = compiled
        .blocks
        .iter()
        .filter_map(|b| Some((b.name.clone(), output_index(b)?)))
        .collect();
    for s in compiled
        .file
        .stmts
        .iter()
        .filter(|s| s.attr(ATTR).is_some())
    {
        let shows = match s.kind {
            StmtKind::Let | StmtKind::Pass | StmtKind::Out => true,
            StmtKind::Param => compiled
                .params
                .iter()
                .any(|p| p.name == s.name.name && param_shows(p.ty)),
            _ => false,
        };
        if shows {
            now.insert(key(s.kind, &s.name.name), 0);
        }
    }
    now
}

/// Thumbnail state kept by the app.
#[derive(Default)]
pub struct Thumbs {
    textures: HashMap<String, TextureHandle>,
    /// The nodes marked `#[preview]` in the last text that parsed
    /// ([`wanted`]).
    previewed: HashMap<String, usize>,
    /// All thumbnails hidden (#86).
    hidden: bool,
    /// A finished bake waiting to be uploaded.
    pending: Option<Baked>,
    /// The size of the uploaded bake (their aspect is the preview's).
    size: (u32, u32),
    /// The last bake, for `session snapshot node` (#104).
    pub last: Option<Baked>,
    /// Time of the last thumbnail bake.
    pub elapsed: Option<Duration>,
    dirty: bool,
}

impl Thumbs {
    /// Track which nodes want a thumbnail. While the text has a parse error
    /// the last good set is kept, like the graph.
    pub fn sync(&mut self, parse_ok: bool, compiled: &Compiled) {
        if !parse_ok {
            return;
        }
        let now = wanted(compiled);
        if now != self.previewed {
            if now.is_empty() {
                self.elapsed = None;
            }
            self.previewed = now;
            self.dirty = true;
        }
    }

    /// Show or hide every thumbnail (#86).
    pub fn set_hidden(&mut self, hidden: bool) {
        if hidden != self.hidden {
            self.hidden = hidden;
            if hidden {
                self.elapsed = None;
            }
            self.dirty = true;
        }
    }

    /// Whether every thumbnail is hidden.
    pub fn hidden(&self) -> bool {
        self.hidden
    }

    /// A finished thumbnail bake.
    pub fn receive(&mut self, baked: Baked, elapsed: Duration) {
        self.last = Some(baked.clone());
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
            self.size = (baked.width, baked.height);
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
                hidden: self.hidden,
                size: self.size,
            };
            ctx.data_mut(|d| d.insert_temp(id(), Arc::new(shown)));
            self.dirty = false;
        }
    }
}

fn shown(ctx: &Context) -> Option<Arc<Shown>> {
    ctx.data(|d| d.get_temp::<Arc<Shown>>(id()))
}

/// Whether node `n` draws a thumbnail now: marked, not collapsed (#17), and
/// thumbnails not hidden (#86).
pub fn is_previewed(ctx: &Context, n: &Node) -> bool {
    !n.collapsed && !all_hidden(ctx) && previewed_output(ctx, n).is_some()
}

/// Whether every thumbnail is hidden (#86).
pub fn all_hidden(ctx: &Context) -> bool {
    shown(ctx).is_some_and(|s| s.hidden)
}

/// The index of the output node `n`'s `#[preview]` shows, if it has one
/// (0 for a plain node), whether or not it is drawn now: for its menu.
pub fn previewed_output(ctx: &Context, n: &Node) -> Option<usize> {
    shown(ctx)?.previewed.get(&node_key(n)?).copied()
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

/// Room a compact node's subtitle takes under its box, in canvas units: its
/// 4-unit gap and one line of the 11-point subtitle font, rounded up.
const SUBTITLE: f32 = 16.0;

/// Where node `n`'s thumbnail goes when the node is drawn at screen rect `r`,
/// at zoom `z`: under the box, and for any node but a block (compact, call
/// and expression nodes, #85, #86) under its subtitle too, so the thumbnail
/// never covers it.
pub fn rect_for(n: &Node, r: Rect, z: f32) -> Rect {
    let below = if n.is_block() { 0.0 } else { SUBTITLE * z };
    rect_under(r.with_max_y(r.bottom() + below), z)
}

/// Draw node `n`'s thumbnail under its screen rect `r`, if it has one and is
/// not collapsed (#17) or hidden (#86): the last good bake, or an empty frame
/// until the first arrives.
pub fn draw(ctx: &Context, painter: &Painter, n: &Node, r: Rect, z: f32) {
    let Some(s) = shown(ctx) else { return };
    let Some(k) = node_key(n) else { return };
    if s.hidden || n.collapsed || !s.previewed.contains_key(&k) {
        return;
    }
    let t = rect_for(n, r, z);
    if !painter.clip_rect().intersects(t) {
        return;
    }
    let radius = CornerRadius::same((3.0 * z).clamp(1.0, 255.0) as u8);
    painter.rect_filled(t, radius, NODE_FILL);
    // The image takes the frame's rounding (#163): its corners never
    // poke out past the border.
    if let Some(&tex) = s.textures.get(&k) {
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        // A non-square bake keeps its aspect inside the square frame; a
        // square one fills it, rounded with the frame.
        let (img, radius) = if s.size.0 == s.size.1 {
            (t, radius)
        } else {
            (fit(t, s.size), CornerRadius::ZERO)
        };
        painter.add(RectShape::filled(img, radius, Color32::WHITE).with_texture(tex, uv));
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
        let (c, extra) = compile(SRC, (64, 64), true, Default::default());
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
        assert_eq!(extra.program.main.outputs.len(), 1);
        assert_eq!(extra.program.main.outputs[0].name, "mask");
        assert_eq!(extra.program.main.outputs[0].ty, Type::Float);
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
        let (c, extra) = compile(src, (16, 16), true, Default::default());
        assert!(!c.has_errors(), "{:?}", c.diagnostics);
        assert_eq!(select(&c.blocks)[0].target, block_output("two", "lo"));
        assert_eq!(extra.unwrap().program.main.outputs[0].ty, Type::Float);

        // `#[preview(dir)]` shows that output instead.
        let named = src.replace("#[preview]", "#[preview(dir)]");
        let (c, extra) = compile(&named, (16, 16), true, Default::default());
        assert!(!c.has_errors(), "{:?}", c.diagnostics);
        assert_eq!(select(&c.blocks)[0].target, block_output("two", "dir"));
        assert_eq!(extra.unwrap().program.main.outputs[0].ty, Type::Vec2);

        // No `#[preview]`: no thumbnail program.
        let off = SRC.replace(", preview]", "]");
        let (c, extra) = compile(&off, (16, 16), true, Default::default());
        assert!(!c.has_errors() && extra.is_none());
    }

    /// Every node kind can be previewed (#86): `#[preview]` written on a
    /// plain `let`, a vector or colour param and an out (as the node menu
    /// writes it) compiles cleanly, stays fmt-clean and adds that item to the
    /// thumbnail program; a scalar param is left out; hiding all builds no
    /// thumbnail program.
    #[test]
    fn lets_params_and_outs_get_thumbnails() {
        use crate::placement::{PreviewAttr, set_preview};
        let src = isoline_lang::fmt::format(
            "param k = 0.25 in 0.0..1.0\nparam off: vec2 = vec2(0.5, -0.25) in -1.0..1.0\nparam tint: color = #ff8040\nlet wave = uv.x * k + 0.5\nout wave = wave * tint\n",
        )
        .unwrap();
        let mut text = src.clone();
        for name in ["k", "off", "tint", "wave"] {
            let file = isoline_lang::parser::parse(&text).file;
            let i = file
                .stmts
                .iter()
                .position(|s| s.name.name == name && s.kind != StmtKind::Out)
                .unwrap();
            text = set_preview(&text, &file, i, &PreviewAttr::On(None));
        }
        let file = isoline_lang::parser::parse(&text).file;
        let o = file
            .stmts
            .iter()
            .position(|s| s.kind == StmtKind::Out)
            .unwrap();
        text = set_preview(&text, &file, o, &PreviewAttr::On(None));
        assert_eq!(isoline_lang::fmt::format(&text).unwrap(), text);
        let (c, extra) = compile(&text, (16, 16), true, Default::default());
        assert!(c.diagnostics.is_empty(), "{text}\n{:?}", c.diagnostics);
        // The main program is the one without attributes.
        assert_eq!(
            c.program,
            compile(&src, (16, 16), true, Default::default()).0.program
        );
        // `wave` the let and `wave` the out are told apart.
        let mut want: Vec<_> = wanted(&c).into_keys().collect();
        want.sort();
        assert_eq!(want, ["off", "out:wave", "tint", "wave"]);
        let extra = extra.expect("a thumbnail program");
        let names: Vec<_> = extra
            .program
            .main
            .outputs
            .iter()
            .map(|o| (o.name.as_str(), o.ty))
            .collect();
        assert_eq!(
            names,
            [
                ("k", Type::Float),
                ("off", Type::Vec2),
                ("tint", Type::Color),
                ("wave", Type::Float),
                ("out:wave", Type::Color),
            ]
        );
        // Hidden: nothing to bake, the same main program.
        let (h, none) = compile(&text, (16, 16), false, Default::default());
        assert!(none.is_none());
        assert_eq!(h.program, c.program);
        // Turned off again: the attribute goes and the text is as before.
        let file = isoline_lang::parser::parse(&text).file;
        let back = set_preview(&text, &file, 3, &PreviewAttr::Off);
        assert!(
            !wanted(&compile(&back, (16, 16), true, Default::default()).0).contains_key("wave")
        );
    }

    /// Values that read passes have thumbnails (#79): a `pass` item marked
    /// `#[preview]` shows its texture, and a `let` reading a pass, its
    /// value; the thumbnail program bakes through its stages, and a
    /// fixed-grid pass has the preview's key, so the pass cache shares it.
    #[test]
    fn passes_and_values_that_read_them_get_thumbnails() {
        let src = "#[preview]
pass p = fbm(uv, freq=3) with res=32
#[preview]
let b = blur(p, 0.05) * 0.5
out o = b + p
";
        let (c, extra) = compile(src, (64, 64), true, Default::default());
        assert!(!c.has_errors(), "{:?}", c.diagnostics);
        let mut want: Vec<_> = wanted(&c).into_keys().collect();
        want.sort();
        assert_eq!(want, ["b", "p"]);
        let extra = extra.expect("a thumbnail program");
        let names: Vec<&str> = extra
            .program
            .main
            .outputs
            .iter()
            .map(|o| o.name.as_str())
            .collect();
        assert_eq!(names, ["p", "b"]);
        assert!(!extra.program.passes.is_empty());
        let baked = isoline_cpu::bake_staged(&extra.program, SIZE, SIZE);
        assert!(baked.data.iter().all(|x| x.is_finite()));
        // The fixed-grid pass has one key in both programs.
        let main = c.staged.unwrap();
        let k = isoline_core::stages::pass_keys(&main, 64, 64);
        let t = isoline_core::stages::pass_keys(&extra.program, SIZE, SIZE);
        let fixed = |s: &isoline_core::Staged, keys: &[u64]| {
            s.passes
                .iter()
                .zip(keys)
                .find(|(p, _)| p.res == isoline_core::Res::Fixed(32))
                .map(|(_, k)| *k)
                .unwrap()
        };
        assert_eq!(fixed(&main, &k), fixed(&extra.program, &t));
    }

    #[test]
    fn the_hidden_setting_round_trips() {
        assert!(decode(&encode(true)));
        assert!(!decode(&encode(false)));
        assert!(!decode("") && !decode("garbage"));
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

    /// Thumbnails take the preview's aspect (#148): [`SIZE`] on the longer
    /// side, the thumbnail program compiled for that size, and drawn
    /// letterboxed in the node's square frame.
    #[test]
    fn thumbnails_follow_the_preview_aspect() {
        assert_eq!(size_for((512, 512)), (SIZE, SIZE));
        assert_eq!(size_for((1024, 512)), (SIZE, SIZE / 2));
        assert_eq!(size_for((256, 512)), (SIZE / 2, SIZE));
        assert_eq!(size_for((4096, 1)), (SIZE, 1));
        assert_eq!(size_for((0, 0)), (SIZE, SIZE));
        let src = "#[preview]
let t = texel
out o = uv.x
";
        let (c, extra) = compile(src, (512, 256), true, Default::default());
        assert!(!c.has_errors(), "{:?}", c.diagnostics);
        let (w, h) = size_for((512, 256));
        let thumb = isoline_cpu::bake_staged(&extra.unwrap().program, w, h);
        let t = thumb.output_planes(&thumb.outputs[0]);
        assert_eq!((t[0][0], t[1][0]), (1.0 / w as f32, 1.0 / h as f32));
        let frame = Rect::from_min_size(pos2(10.0, 20.0), vec2(96.0, 96.0));
        assert_eq!(
            fit(frame, (2, 1)),
            Rect::from_min_size(pos2(10.0, 44.0), vec2(96.0, 48.0))
        );
        assert_eq!(
            fit(frame, (1, 2)),
            Rect::from_min_size(pos2(34.0, 20.0), vec2(48.0, 96.0))
        );
        assert_eq!(fit(frame, (7, 7)), frame);
        // A wide pane letterboxes a 2:1 picture by height.
        let pane = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 100.0));
        assert_eq!(
            fit(pane, (2, 1)),
            Rect::from_min_size(pos2(100.0, 0.0), vec2(200.0, 100.0))
        );
    }

    #[test]
    fn thumbnail_bakes_match_the_block_output() {
        let (_, extra) = compile(SRC, (64, 64), true, Default::default());
        let thumb = isoline_cpu::bake_staged(&extra.unwrap().program, 16, 16);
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
        // A compact node's thumbnail clears its subtitle (#86); a block's
        // sits right under its box.
        let src = "param k = 0.5\nlet a = uv.x * k\nblock b(v: float = a) -> o: float {\n    v\n}\nout o = b.o\n";
        let nodes = crate::graph::build(src, &crate::doc::compile_at(src, 16)).nodes;
        let node = |name: &str| nodes.iter().find(|n| n.name == name).unwrap();
        assert_eq!(rect_for(node("b"), r, 1.0), rect_under(r, 1.0));
        let t = rect_for(node("a"), r, 2.0);
        assert_eq!(t.top(), r.bottom() + (SUBTITLE + GAP) * 2.0);
        assert_eq!(t.center().x, r.center().x);
        let t = rect_under(r, 0.5);
        assert_eq!(t.size(), vec2(SHOWN * 0.5, SHOWN * 0.5));
    }
}
