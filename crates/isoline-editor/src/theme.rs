//! The terminal look (docs/guides/editor.md): monospace everywhere, one accent,
//! square corners, no shadows, box-drawing borders with inset titles. The node
//! canvas is the exception: rounded node boxes on a dotted field.

use egui::{
    Color32, CornerRadius, FontFamily, FontId, Painter, Rect, Shadow, Stroke, StrokeKind,
    TextStyle, Ui, UiBuilder, pos2, vec2,
};

pub const BG: Color32 = Color32::from_rgb(0x0c, 0x0c, 0x0c);
pub const PANEL: Color32 = Color32::from_rgb(0x12, 0x12, 0x12);
pub const BORDER: Color32 = Color32::from_rgb(0x3a, 0x3a, 0x3a);
pub const TEXT: Color32 = Color32::from_rgb(0xc8, 0xc8, 0xc8);
pub const DIM: Color32 = Color32::from_rgb(0x6c, 0x6c, 0x6c);
/// `#[...]` attributes in code (#94): the comment colour (`DIM`) at about 50%
/// over the pane, so `#[pos(...)]` lines recede. On the cursor's line they are
/// drawn in `DIM`.
pub const ATTR: Color32 = Color32::from_rgb(0x3c, 0x3c, 0x3c);
pub const ACCENT: Color32 = Color32::from_rgb(0xff, 0xb0, 0x00);
pub const ERROR: Color32 = Color32::from_rgb(0xff, 0x5f, 0x5f);
pub const WARNING: Color32 = Color32::from_rgb(0xd7, 0xaf, 0x5f);
pub const OK: Color32 = Color32::from_rgb(0x87, 0xaf, 0x87);
/// What an external program points out, changes or says (#104): marks, toasts, the
/// status bar's indicator.
pub const AGENT: Color32 = Color32::from_rgb(0xd7, 0x87, 0xff);

// The node canvas ("modern console", after n8n): a near-black field with a
// faint dot grid, dark-grey rounded nodes with a thin border.
pub const CANVAS_BG: Color32 = Color32::from_rgb(0x08, 0x08, 0x08);
pub const CANVAS_DOT: Color32 = Color32::from_rgb(0x2c, 0x2c, 0x2c);
pub const NODE_FILL: Color32 = Color32::from_rgb(0x1a, 0x1a, 0x1a);
pub const NODE_BORDER: Color32 = Color32::from_rgb(0x36, 0x36, 0x36);
pub const PORT: Color32 = Color32::from_rgb(0x5a, 0x5a, 0x5a);

/// The stripe on a block node's left edge.
pub const BLOCK: Color32 = Color32::from_rgb(0x5f, 0x87, 0xaf);

/// The stripe on a `pass` node's left edge, and the `▦` mark on nodes that
/// call a multi-pass builtin (#79, docs/design/passes.md): a muted blue,
/// greyer and darker than [`BLOCK`] so the two kinds stay apart.
pub const PASS: Color32 = Color32::from_rgb(0x5a, 0x6e, 0x96);

// Port colours by type: muted, so the amber accent stays for selection.
pub const TY_FLOAT: Color32 = Color32::from_rgb(0xa0, 0xa8, 0xb0);
pub const TY_INT: Color32 = Color32::from_rgb(0x7f, 0x8a, 0x96);
pub const TY_VEC2: Color32 = Color32::from_rgb(0x8f, 0xb0, 0x8f);
pub const TY_VEC3: Color32 = Color32::from_rgb(0x6f, 0xa8, 0xa8);
pub const TY_VEC4: Color32 = Color32::from_rgb(0xa5, 0x93, 0xc0);
pub const TY_COLOR: Color32 = Color32::from_rgb(0xc0, 0x8a, 0x9e);
pub const TY_SDF: Color32 = Color32::from_rgb(0x87, 0xaf, 0xd7);
/// A port whose type the checker could not tell.
pub const TY_UNKNOWN: Color32 = PORT;

/// The colour of a port carrying `ty` (`None`: unknown).
pub fn type_color(ty: Option<isoline_core::Type>) -> Color32 {
    use isoline_core::Type;
    match ty {
        Some(Type::Float) => TY_FLOAT,
        Some(Type::Int) => TY_INT,
        Some(Type::Vec2) => TY_VEC2,
        Some(Type::Vec3) => TY_VEC3,
        Some(Type::Vec4) => TY_VEC4,
        Some(Type::Color) => TY_COLOR,
        Some(Type::Sdf) => TY_SDF,
        None => TY_UNKNOWN,
    }
}

pub const FONT_SIZE: f32 = 13.0;

pub fn mono() -> FontId {
    FontId::new(FONT_SIZE, FontFamily::Monospace)
}

pub fn apply(ctx: &egui::Context) {
    ctx.all_styles_mut(|s| {
        for style in [
            TextStyle::Small,
            TextStyle::Body,
            TextStyle::Button,
            TextStyle::Heading,
            TextStyle::Monospace,
        ] {
            s.text_styles.insert(style, mono());
        }
        s.spacing.item_spacing = vec2(6.0, 2.0);
        s.spacing.button_padding = vec2(4.0, 0.0);
        s.spacing.interact_size.y = 16.0;
        s.spacing.slider_rail_height = 2.0;
        // Labels are status text or click targets (output tabs, the status
        // bar, diagnostics), never text to select: a clickable label then
        // senses clicks only and gets the hand cursor ([`hand_cursor`]).
        s.interaction.selectable_labels = false;
        let v = &mut s.visuals;
        v.dark_mode = true;
        v.panel_fill = BG;
        v.window_fill = PANEL;
        v.extreme_bg_color = BG;
        v.faint_bg_color = PANEL;
        v.override_text_color = Some(TEXT);
        v.window_stroke = Stroke::new(1.0, BORDER);
        v.window_corner_radius = CornerRadius::ZERO;
        v.menu_corner_radius = CornerRadius::ZERO;
        v.window_shadow = Shadow::NONE;
        v.popup_shadow = Shadow::NONE;
        v.selection.bg_fill = Color32::from_rgb(0x8a, 0x60, 0x00);
        v.selection.stroke = Stroke::new(1.0, ACCENT);
        v.text_cursor.stroke = Stroke::new(2.0, ACCENT);
        v.hyperlink_color = ACCENT;
        v.error_fg_color = ERROR;
        v.warn_fg_color = WARNING;
        for w in [
            &mut v.widgets.noninteractive,
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            w.corner_radius = CornerRadius::ZERO;
            w.expansion = 0.0;
            w.bg_stroke = Stroke::new(1.0, BORDER);
            w.fg_stroke = Stroke::new(1.0, TEXT);
            w.bg_fill = PANEL;
            w.weak_bg_fill = PANEL;
        }
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
        // Slider rails: `━━━●───` (filled part in the accent colour).
        v.widgets.inactive.bg_fill = BORDER;
        v.widgets.hovered.bg_fill = DIM;
        v.widgets.active.bg_fill = ACCENT;
        v.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT);
        v.slider_trailing_fill = true;
        v.widgets.hovered.fg_stroke = Stroke::new(1.0, ACCENT);
        v.widgets.hovered.bg_stroke = Stroke::new(1.0, DIM);
        v.widgets.active.fg_stroke = Stroke::new(1.0, ACCENT);
        v.widgets.active.bg_stroke = Stroke::new(1.0, ACCENT);
    });
}

/// Draw a box-drawing style pane in `rect` with `title` inset in the top
/// border (and an optional right-aligned `info`), then run `add` inside it.
pub fn pane<R>(
    ui: &mut Ui,
    rect: Rect,
    title: &str,
    info: &str,
    focused: bool,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    let p = ui.painter_at(rect.expand(1.0));
    let ch = char_width(ui);
    let half = (ch * 0.5).round();
    let top = rect.top() + half + 4.0;
    let frame = Rect::from_min_max(pos2(rect.left() + half, top), rect.max - vec2(half, half));
    let border = if focused { ACCENT } else { BORDER };
    p.rect_stroke(
        frame,
        CornerRadius::ZERO,
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );
    inset(
        &p,
        pos2(frame.left() + ch * 1.0, top),
        &format!(" {title} "),
        if focused { ACCENT } else { TEXT },
    );
    if !info.is_empty() {
        let w = (info.chars().count() as f32 + 2.0) * ch;
        inset(
            &p,
            pos2(frame.right() - ch - w, top),
            &format!(" {info} "),
            DIM,
        );
    }
    let inner = frame
        .shrink2(vec2(ch, 0.0))
        .with_min_y(top + 9.0)
        .with_max_y(frame.bottom() - 4.0);
    let mut child = ui.new_child(UiBuilder::new().max_rect(inner));
    child.set_clip_rect(inner);
    add(&mut child)
}

fn inset(p: &Painter, left_center: egui::Pos2, text: &str, color: Color32) {
    let galley = p.layout_no_wrap(text.to_string(), mono(), color);
    let r = Rect::from_min_size(
        pos2(left_center.x, left_center.y - galley.size().y / 2.0),
        galley.size(),
    );
    p.rect_filled(r, CornerRadius::ZERO, BG);
    p.galley(r.min, galley, color);
}

pub fn char_width(ui: &Ui) -> f32 {
    ui.ctx().fonts_mut(|f| f.glyph_width(&mono(), 'M'))
}

pub fn row_height(ui: &Ui) -> f32 {
    ui.ctx().fonts_mut(|f| f.row_height(&mono()))
}

/// Whether a widget sensing `sense` is clickable, so it gets the hand
/// cursor: it takes clicks but not drags (buttons, menu entries, toggles,
/// clickable labels; not text fields, sliders or the canvas).
pub fn is_clickable(sense: egui::Sense, enabled: bool) -> bool {
    enabled && sense.senses_click() && !sense.senses_drag()
}

/// Show the hand cursor over whatever clickable widget the pointer is on
/// (#46), unless something already chose a cursor this frame. Called once,
/// after the whole frame is laid out.
pub fn hand_cursor(ctx: &egui::Context) {
    if ctx.output(|o| o.cursor_icon) != egui::CursorIcon::Default {
        return;
    }
    let hovered = ctx.interaction_snapshot(|s| s.hovered.clone());
    let clickable = hovered.into_iter().any(|id| {
        ctx.read_response(id)
            .is_some_and(|r| r.contains_pointer() && is_clickable(r.sense, r.enabled()))
    });
    if clickable {
        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use isoline_core::Type;

    #[test]
    fn only_click_only_widgets_get_the_hand() {
        use egui::Sense;
        assert!(is_clickable(Sense::click(), true));
        assert!(!is_clickable(Sense::click(), false), "disabled");
        assert!(!is_clickable(Sense::click_and_drag(), true), "canvas, text");
        assert!(!is_clickable(Sense::drag(), true), "slider");
        assert!(!is_clickable(Sense::hover(), true));
    }

    #[test]
    fn every_type_has_its_own_muted_port_colour() {
        let all = [
            Type::Float,
            Type::Int,
            Type::Vec2,
            Type::Vec3,
            Type::Vec4,
            Type::Color,
            Type::Sdf,
        ];
        // Exhaustive: a new checker type fails to compile here until it is
        // added to the palette.
        for t in all {
            match t {
                Type::Float
                | Type::Int
                | Type::Vec2
                | Type::Vec3
                | Type::Vec4
                | Type::Color
                | Type::Sdf => {}
            }
        }
        let mut colors: Vec<Color32> = all.iter().map(|&t| type_color(Some(t))).collect();
        colors.push(type_color(None));
        for (i, a) in colors.iter().enumerate() {
            assert_ne!(*a, ACCENT, "the accent is reserved for selection");
            assert_ne!(*a, ERROR);
            for b in &colors[i + 1..] {
                assert_ne!(a, b, "two types share a colour");
            }
            // Muted: no channel near full saturation like the accent.
            let [r, g, b, _] = a.to_array();
            assert!(
                r.max(g).max(b) - r.min(g).min(b) < 0x70,
                "{a:?} is not muted"
            );
        }
        assert_eq!(type_color(None), TY_UNKNOWN);
    }
}
