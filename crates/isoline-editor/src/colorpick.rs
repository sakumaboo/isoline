//! The colour picker behind every colour swatch (#50): node inputs, a node's
//! swatch strip, the params pane, the code pane and the node editor.
//!
//! A compact, terminal-styled popup:
//!
//! ```text
//! ┌ tint ─────────────────────── × ┐
//! │ ┌───────────────────────────┐  │
//! │ │  saturation × value       │  │
//! │ └───────────────────────────┘  │
//! │ ▇▇  ━━━━━━ hue ━━━━━━━━━━━━━   │
//! │ ▇▇  ░░░░░░ alpha ░░░░░░░░░░░   │   (alpha only for a literal with alpha digits)
//! │ #ffcd75   255  205  117  255   │
//! │   hex      r    g    b    a    │
//! │ in this file                   │
//! │ ▇ ▇ ▇ ▇ ▇ ▇ ▇ ▇                │
//! └────────────────────────────────┘
//! ```
//!
//! It edits sRGBA bytes; the caller writes them back as a literal in that
//! literal's own form ([`crate::widgets::Hex::write`]). Hue and saturation are
//! kept across frames, so dragging through grey or black does not lose them.
//! While one of its text fields has the keyboard, [`has_keyboard`] tells the
//! app to leave NORMAL-mode keys alone.

use egui::{
    Align2, Color32, CornerRadius, FontId, Id, Mesh, Pos2, Rect, Sense, Shape, Stroke, StrokeKind,
    Ui, pos2, vec2,
};

use crate::theme::{ACCENT, BORDER, DIM, PANEL};

/// Width of the picker's body.
const W: f32 = 240.0;
/// Height of the saturation/value square.
const SV_H: f32 = 150.0;
/// Height of the hue and alpha bars.
const BAR_H: f32 = 12.0;
/// Size of a palette swatch.
const CHIP: f32 = 18.0;
/// Most palette swatches shown (two rows).
const MAX_CHIPS: usize = 22;

/// sRGB bytes → hue (0..1), saturation, value.
pub fn rgb_to_hsv([r, g, b]: [u8; 3]) -> [f32; 3] {
    let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let h = if d == 0.0 {
        0.0
    } else if max == r {
        ((g - b) / d).rem_euclid(6.0) / 6.0
    } else if max == g {
        ((b - r) / d + 2.0) / 6.0
    } else {
        ((r - g) / d + 4.0) / 6.0
    };
    let s = if max == 0.0 { 0.0 } else { d / max };
    [h, s, max]
}

/// Hue (0..1), saturation, value → sRGB bytes.
pub fn hsv_to_rgb([h, s, v]: [f32; 3]) -> [u8; 3] {
    let h = h.rem_euclid(1.0) * 6.0;
    let c = v * s;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    let byte = |f: f32| ((f + m).clamp(0.0, 1.0) * 255.0).round() as u8;
    [byte(r), byte(g), byte(b)]
}

/// The HSV to show for `rgb`: `kept` if it still names `rgb` (so hue and
/// saturation survive grey and black), else converted, keeping `kept`'s hue
/// (and saturation) where `rgb` has none.
pub fn hsv_for(rgb: [u8; 3], kept: Option<[f32; 3]>) -> [f32; 3] {
    if let Some(k) = kept
        && hsv_to_rgb(k) == rgb
    {
        return k;
    }
    let mut hsv = rgb_to_hsv(rgb);
    if let Some(k) = kept {
        if hsv[2] == 0.0 {
            hsv[0] = k[0];
            hsv[1] = k[1];
        } else if hsv[1] == 0.0 {
            hsv[0] = k[0];
        }
    }
    hsv
}

/// The hex field's text for `rgba`: `#rrggbb`, with `aa` when `alpha`.
pub fn hex_text(rgba: [u8; 4], alpha: bool) -> String {
    let [r, g, b, a] = rgba;
    if alpha {
        format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
    } else {
        format!("#{r:02x}{g:02x}{b:02x}")
    }
}

/// A typed hex colour (with or without `#`, any literal form); alpha is
/// kept from `like` when the text has none.
pub fn parse_hex(text: &str, like: [u8; 4]) -> Option<[u8; 4]> {
    let t = text.trim();
    let t = t.strip_prefix('#').unwrap_or(t);
    let h = crate::widgets::Hex::parse(&format!("#{t}"))?;
    let mut rgba = h.rgba;
    if h.digits % 4 != 0 {
        rgba[3] = like[3];
    }
    Some(rgba)
}

/// The colours of a file's literals, each once, in order, for the palette.
pub fn palette(text: &str) -> Vec<[u8; 4]> {
    let mut out: Vec<[u8; 4]> = Vec::new();
    for (_, h) in crate::widgets::color_literals(text) {
        if !out.contains(&h.rgba) {
            out.push(h.rgba);
        }
    }
    out
}

/// Whether one of the picker's fields has the keyboard: NORMAL-mode keys
/// must then go to it. (egui drops the focus of a field that is no longer
/// drawn, so a closed picker never holds it.)
pub fn has_keyboard(ctx: &egui::Context) -> bool {
    let field = ctx.data(|d| d.get_temp::<Option<Id>>(focus_id()).flatten());
    field.is_some_and(|f| ctx.memory(|m| m.has_focus(f)))
}

fn focus_id() -> Id {
    Id::unique("isoline-colorpick-focus")
}

/// What a popup did this frame.
pub struct Popup {
    /// The colour changed (by a drag, a typed value or a palette pick).
    pub changed: bool,
    /// Esc, the close button, or a click elsewhere.
    pub close: bool,
    /// Where it was drawn, for callers that close on clicks outside their own
    /// panel.
    pub rect: Rect,
}

/// A picker popup titled `title` with its top-left at `at` (kept on screen),
/// editing `rgba`. `alpha` shows the alpha bar and field; `palette` is the
/// colours offered as swatches; `fresh` is true on the frame it opened (that
/// click is not a click elsewhere).
pub fn popup(
    ctx: &egui::Context,
    at: Pos2,
    title: &str,
    rgba: &mut [u8; 4],
    alpha: bool,
    palette: &[[u8; 4]],
    fresh: bool,
) -> Popup {
    let mut close = false;
    let area = egui::Area::new(Id::unique("isoline-colorpick"))
        .order(egui::Order::Foreground)
        .fixed_pos(at)
        .constrain(true)
        .show(ctx, |ui| {
            // Last frame's extent takes every press inside it first, so a
            // press on a field that does not sense drags never starts a drag
            // on the canvas underneath.
            let bg = Id::unique("isoline-colorpick-bg");
            if let Some(r) = ui.data(|d| d.get_temp::<Rect>(bg)) {
                ui.interact(r, bg, Sense::click_and_drag());
            }
            egui::Frame::NONE
                .fill(PANEL)
                .stroke(Stroke::new(1.0, ACCENT))
                .corner_radius(CornerRadius::same(4))
                .inner_margin(crate::theme::margin(crate::theme::PAD_POPUP))
                .show(ui, |ui| {
                    ui.set_width(W);
                    ui.spacing_mut().item_spacing = vec2(crate::theme::GAP_M, crate::theme::GAP_M);
                    ui.horizontal(|ui| {
                        ui.colored_label(ACCENT, title);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let x = ui.add(
                                egui::Label::new(egui::RichText::new("×").color(DIM))
                                    .sense(Sense::click()),
                            );
                            if x.hovered() {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            close |= x.clicked();
                        });
                    });
                    body(ui, rgba, alpha, palette)
                })
                .inner
        });
    ctx.data_mut(|d| d.insert_temp(Id::unique("isoline-colorpick-bg"), area.response.rect));
    let esc = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    close |= esc || (!fresh && area.response.clicked_elsewhere());
    Popup {
        changed: area.inner,
        close,
        rect: area.response.rect,
    }
}

/// The picker itself: `true` if `rgba` changed.
fn body(ui: &mut Ui, rgba: &mut [u8; 4], alpha: bool, palette: &[[u8; 4]]) -> bool {
    let hsv_id = Id::unique("isoline-colorpick-hsv");
    let kept = ui.data(|d| d.get_temp::<[f32; 3]>(hsv_id));
    let rgb = [rgba[0], rgba[1], rgba[2]];
    let mut hsv = hsv_for(rgb, kept);
    let before = *rgba;
    let painter = ui.painter().clone();

    // Saturation × value.
    let (sv, r) = ui.allocate_exact_size(vec2(W, SV_H), Sense::click_and_drag());
    painter.add(sv_mesh(sv, hsv[0]));
    painter.rect_stroke(sv, 0.0, Stroke::new(1.0, BORDER), StrokeKind::Outside);
    if r.is_pointer_button_down_on()
        && let Some(p) = r.interact_pointer_pos()
    {
        hsv[1] = ((p.x - sv.left()) / sv.width()).clamp(0.0, 1.0);
        hsv[2] = 1.0 - ((p.y - sv.top()) / sv.height()).clamp(0.0, 1.0);
    }
    let at = pos2(
        sv.left() + hsv[1] * sv.width(),
        sv.top() + (1.0 - hsv[2]) * sv.height(),
    );
    painter.circle_stroke(at, 6.0, Stroke::new(2.0, Color32::WHITE));
    painter.circle_stroke(at, 7.5, Stroke::new(1.0, Color32::BLACK));
    hover_hand(ui, &r);

    // Preview swatch beside the hue (and alpha) bars.
    let bars_h = if alpha { BAR_H * 2.0 + 6.0 } else { BAR_H };
    let prev_w = bars_h.max(22.0) + 6.0;
    let (row, _) = ui.allocate_exact_size(vec2(W, bars_h.max(22.0)), Sense::hover());
    let preview = Rect::from_min_size(row.min, vec2(prev_w, row.height()));
    let bars_x = preview.right() + 8.0;
    let bar = |k: f32| {
        let y = row.center().y - bars_h / 2.0 + k * (BAR_H + 6.0);
        Rect::from_min_max(pos2(bars_x, y), pos2(row.right(), y + BAR_H))
    };
    let hue = bar(0.0);
    let hr = ui.interact(
        hue,
        Id::unique("isoline-colorpick-hue"),
        Sense::click_and_drag(),
    );
    painter.add(hue_mesh(hue));
    if hr.is_pointer_button_down_on()
        && let Some(p) = hr.interact_pointer_pos()
    {
        hsv[0] = ((p.x - hue.left()) / hue.width()).clamp(0.0, 0.9999);
    }
    bar_handle(&painter, hue, hsv[0]);
    hover_hand(ui, &hr);
    let [nr, ng, nb] = hsv_to_rgb(hsv);
    if alpha {
        let a = bar(1.0);
        let ar = ui.interact(
            a,
            Id::unique("isoline-colorpick-alpha"),
            Sense::click_and_drag(),
        );
        checker(&painter, a, 4.0);
        painter.add(alpha_mesh(a, [nr, ng, nb]));
        if ar.is_pointer_button_down_on()
            && let Some(p) = ar.interact_pointer_pos()
        {
            rgba[3] = (((p.x - a.left()) / a.width()).clamp(0.0, 1.0) * 255.0).round() as u8;
        }
        bar_handle(&painter, a, rgba[3] as f32 / 255.0);
        hover_hand(ui, &ar);
    }
    rgba[0] = nr;
    rgba[1] = ng;
    rgba[2] = nb;
    checker(&painter, preview, 5.0);
    let [r0, g0, b0, a0] = *rgba;
    painter.rect(
        preview,
        CornerRadius::same(3),
        Color32::from_rgba_unmultiplied(r0, g0, b0, a0),
        Stroke::new(1.0, BORDER),
        StrokeKind::Inside,
    );

    // Hex and component fields on one row, one height, each labelled
    // under its centre (#163).
    let font = FontId::monospace(crate::theme::FONT_SIZE);
    let mut focused: Option<Id> = None;
    let fields = 3 + usize::from(alpha);
    let (row, _) = ui.allocate_exact_size(vec2(W, crate::theme::ROW_H), Sense::hover());
    let rects = field_rects(row, fields);
    let row_h = crate::theme::row_height(ui);
    let my = ((crate::theme::ROW_H - row_h) * 0.5).floor().max(0.0);
    let hex_id = Id::unique("isoline-colorpick-hex");
    let editing = ui.memory(|m| m.has_focus(hex_id));
    let mut buf = if editing {
        ui.data(|d| d.get_temp::<String>(hex_id))
            .unwrap_or_else(|| hex_text(*rgba, alpha))
    } else {
        ui.data_mut(|d| d.remove::<String>(hex_id));
        hex_text(*rgba, alpha)
    };
    let hr = ui.put(
        rects[0],
        egui::TextEdit::singleline(&mut buf)
            .id(hex_id)
            .font(font.clone())
            .desired_width(f32::INFINITY)
            .min_size(rects[0].size())
            .margin(vec2(crate::theme::GAP_S, my)),
    );
    if hr.has_focus() {
        focused = Some(hr.id);
        ui.data_mut(|d| d.insert_temp(hex_id, buf.clone()));
    }
    let mut typed = None;
    if hr.lost_focus() || (hr.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))) {
        typed = parse_hex(&buf, *rgba);
    }
    let mut comps = *rgba;
    for (v, r) in comps.iter_mut().zip(&rects[1..]) {
        let d = ui.put(*r, egui::DragValue::new(v).range(0..=255).speed(0.5));
        if d.has_focus() {
            focused = Some(d.id);
        }
    }
    if comps != *rgba {
        typed = Some(comps);
    }
    if let Some(t) = typed {
        *rgba = t;
        hsv = hsv_for([t[0], t[1], t[2]], Some(hsv));
    }
    let (labels, _) = ui.allocate_exact_size(vec2(W, 10.0), Sense::hover());
    let small = FontId::monospace(10.0);
    for (r, s) in rects.iter().zip(["hex", "r", "g", "b", "a"]) {
        painter.text(
            pos2(r.center().x, labels.center().y),
            Align2::CENTER_CENTER,
            s,
            small.clone(),
            DIM,
        );
    }

    // Colours already in the file.
    let chips: Vec<[u8; 4]> = palette.iter().copied().take(MAX_CHIPS).collect();
    if !chips.is_empty() {
        ui.add_space(crate::theme::GAP_XS);
        ui.colored_label(DIM, "in this file");
        let per_row = ((W + 4.0) / (CHIP + 4.0)).floor() as usize;
        let rows = chips.len().div_ceil(per_row);
        let (area, _) =
            ui.allocate_exact_size(vec2(W, rows as f32 * (CHIP + 4.0) - 4.0), Sense::hover());
        for (k, c) in chips.iter().enumerate() {
            let x = area.left() + (k % per_row) as f32 * (CHIP + 4.0);
            let y = area.top() + (k / per_row) as f32 * (CHIP + 4.0);
            let chip = Rect::from_min_size(pos2(x, y), vec2(CHIP, CHIP));
            let cr = ui.interact(
                chip,
                Id::unique(("isoline-colorpick-chip", k)),
                Sense::click(),
            );
            checker(&painter, chip, 4.5);
            let current = *c == *rgba;
            let stroke = if current || cr.hovered() {
                Stroke::new(1.5, ACCENT)
            } else {
                Stroke::new(1.0, BORDER)
            };
            painter.rect(
                chip,
                CornerRadius::same(3),
                Color32::from_rgba_unmultiplied(c[0], c[1], c[2], c[3]),
                stroke,
                StrokeKind::Inside,
            );
            hover_hand(ui, &cr);
            if cr.clicked() {
                *rgba = if alpha {
                    *c
                } else {
                    [c[0], c[1], c[2], rgba[3]]
                };
                hsv = hsv_for([c[0], c[1], c[2]], Some(hsv));
            }
        }
    }

    ui.data_mut(|d| {
        d.insert_temp(hsv_id, hsv);
        d.insert_temp(focus_id(), focused);
    });
    *rgba != before
}

/// Width of the hex field.
const HEX_W: f32 = 86.0;

/// The hex field, then `fields` component fields, across `row` (#163):
/// one top edge and height, a gap between, the last ending at the row's
/// right edge.
fn field_rects(row: Rect, fields: usize) -> Vec<Rect> {
    let gap = crate::theme::GAP_M;
    let num_w = (row.width() - HEX_W - gap * fields as f32) / fields as f32;
    let mut out = vec![Rect::from_min_size(row.min, vec2(HEX_W, row.height()))];
    for k in 0..fields {
        let x = row.left() + HEX_W + gap + k as f32 * (num_w + gap);
        out.push(Rect::from_min_size(
            pos2(x, row.top()),
            vec2(num_w, row.height()),
        ));
    }
    out
}

fn hover_hand(ui: &Ui, r: &egui::Response) {
    if r.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
}

/// The saturation (x) × value (y) square at hue `h`, as a shaded grid.
fn sv_mesh(rect: Rect, h: f32) -> Shape {
    const N: usize = 16;
    let mut mesh = Mesh::default();
    for j in 0..=N {
        for i in 0..=N {
            let (s, v) = (i as f32 / N as f32, 1.0 - j as f32 / N as f32);
            let [r, g, b] = hsv_to_rgb([h, s, v]);
            let p = pos2(
                rect.left() + s * rect.width(),
                rect.top() + (1.0 - v) * rect.height(),
            );
            mesh.colored_vertex(p, Color32::from_rgb(r, g, b));
        }
    }
    grid(&mut mesh, N, N);
    Shape::mesh(mesh)
}

/// A horizontal hue rainbow.
fn hue_mesh(rect: Rect) -> Shape {
    const N: usize = 24;
    let mut mesh = Mesh::default();
    for j in 0..=1 {
        for i in 0..=N {
            let t = i as f32 / N as f32;
            let [r, g, b] = hsv_to_rgb([t.min(0.9999), 1.0, 1.0]);
            let p = pos2(
                rect.left() + t * rect.width(),
                rect.top() + j as f32 * rect.height(),
            );
            mesh.colored_vertex(p, Color32::from_rgb(r, g, b));
        }
    }
    grid(&mut mesh, N, 1);
    Shape::mesh(mesh)
}

/// Transparent to opaque `rgb`, left to right.
fn alpha_mesh(rect: Rect, [r, g, b]: [u8; 3]) -> Shape {
    let mut mesh = Mesh::default();
    for j in 0..=1 {
        for i in 0..=1 {
            let p = pos2(
                rect.left() + i as f32 * rect.width(),
                rect.top() + j as f32 * rect.height(),
            );
            let a = if i == 0 { 0 } else { 255 };
            mesh.colored_vertex(p, Color32::from_rgba_unmultiplied(r, g, b, a));
        }
    }
    grid(&mut mesh, 1, 1);
    Shape::mesh(mesh)
}

/// Triangles for an `nx` × `ny` grid of vertices laid out row by row.
fn grid(mesh: &mut Mesh, nx: usize, ny: usize) {
    let w = (nx + 1) as u32;
    for j in 0..ny as u32 {
        for i in 0..nx as u32 {
            let a = j * w + i;
            mesh.add_triangle(a, a + 1, a + w);
            mesh.add_triangle(a + 1, a + w + 1, a + w);
        }
    }
}

/// A checkerboard behind translucent colours.
fn checker(painter: &egui::Painter, rect: Rect, size: f32) {
    painter.rect_filled(rect, 0.0, Color32::from_gray(0x50));
    let (nx, ny) = (
        (rect.width() / size).ceil() as usize,
        (rect.height() / size).ceil() as usize,
    );
    for j in 0..ny {
        for i in 0..nx {
            if (i + j) % 2 == 0 {
                let min = rect.min + vec2(i as f32 * size, j as f32 * size);
                let cell = Rect::from_min_size(min, vec2(size, size)).intersect(rect);
                painter.rect_filled(cell, 0.0, Color32::from_gray(0x80));
            }
        }
    }
}

/// The handle on a bar at `t` (0..1).
fn bar_handle(painter: &egui::Painter, bar: Rect, t: f32) {
    let x = bar.left() + t * bar.width();
    let h = Rect::from_center_size(pos2(x, bar.center().y), vec2(6.0, bar.height() + 6.0));
    painter.rect(
        h,
        CornerRadius::same(2),
        Color32::TRANSPARENT,
        Stroke::new(2.0, Color32::WHITE),
        StrokeKind::Middle,
    );
    painter.rect_stroke(
        h.expand(1.5),
        2.0,
        Stroke::new(1.0, Color32::BLACK),
        StrokeKind::Middle,
    );
    painter.rect_stroke(bar, 0.0, Stroke::new(1.0, BORDER), StrokeKind::Outside);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hsv_round_trips_every_byte_colour_sample() {
        for r in (0..=255).step_by(17) {
            for g in (0..=255).step_by(51) {
                for b in (0..=255).step_by(85) {
                    let c = [r as u8, g as u8, b as u8];
                    assert_eq!(hsv_to_rgb(rgb_to_hsv(c)), c, "{c:?}");
                }
            }
        }
        assert_eq!(rgb_to_hsv([255, 0, 0]), [0.0, 1.0, 1.0]);
        assert_eq!(hsv_to_rgb([1.0 / 3.0, 1.0, 1.0]), [0, 255, 0]);
    }

    #[test]
    fn hue_survives_grey_and_black() {
        let red = [0.0, 1.0, 1.0];
        let blue = [2.0 / 3.0, 0.8, 0.5];
        // Still the same colour: the kept HSV is used as it is.
        assert_eq!(hsv_for(hsv_to_rgb(blue), Some(blue)), blue);
        // Black keeps hue and saturation; grey keeps the hue.
        assert_eq!(hsv_for([0, 0, 0], Some(blue)), [blue[0], blue[1], 0.0]);
        let grey = hsv_for([128, 128, 128], Some(blue));
        assert_eq!((grey[0], grey[1]), (blue[0], 0.0));
        // A new colour converts.
        assert_eq!(hsv_for([255, 0, 0], Some(blue)), red);
        assert_eq!(hsv_for([255, 0, 0], None), red);
    }

    #[test]
    fn hex_field_text() {
        assert_eq!(hex_text([0xff, 0xcd, 0x75, 0x80], false), "#ffcd75");
        assert_eq!(hex_text([0xff, 0xcd, 0x75, 0x80], true), "#ffcd7580");
        let like = [1, 2, 3, 0x40];
        assert_eq!(parse_hex("ffcd75", like), Some([0xff, 0xcd, 0x75, 0x40]));
        assert_eq!(parse_hex(" #FC8 ", like), Some([0xff, 0xcc, 0x88, 0x40]));
        assert_eq!(parse_hex("#00000080", like), Some([0, 0, 0, 0x80]));
        assert_eq!(parse_hex("#fc8a", like), Some([0xff, 0xcc, 0x88, 0xaa]));
        assert_eq!(parse_hex("nope", like), None);
        assert_eq!(parse_hex("#12345", like), None);
    }

    #[test]
    fn the_fields_share_one_row() {
        let row = Rect::from_min_size(pos2(10.0, 50.0), vec2(W, crate::theme::ROW_H));
        for fields in [3, 4] {
            let rs = field_rects(row, fields);
            assert_eq!(rs.len(), fields + 1);
            for r in &rs {
                assert_eq!(r.top(), row.top());
                assert_eq!(r.height(), row.height());
            }
            assert_eq!(rs[0].left(), row.left());
            assert!((rs[fields].right() - row.right()).abs() < 1e-3);
            for w in rs.windows(2) {
                assert!((w[1].left() - w[0].right() - crate::theme::GAP_M).abs() < 1e-3);
            }
            // The component fields are the same width.
            assert!(
                rs[1..]
                    .iter()
                    .all(|r| (r.width() - rs[1].width()).abs() < 1e-3)
            );
        }
    }

    #[test]
    fn palette_lists_each_colour_once() {
        let p = palette("#[color(#ffb000)]\nparam a = #fff\nout o = a * #ffffff + #000\n");
        assert_eq!(
            p,
            [[0xff, 0xb0, 0, 255], [255, 255, 255, 255], [0, 0, 0, 255]]
        );
    }
}
