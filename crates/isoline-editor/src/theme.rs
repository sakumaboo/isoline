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
/// The row under the pointer or the keyboard (#163): menu entries, list
/// rows, palette and completion entries, a hovered or focused button.
pub const HOVER: Color32 = Color32::from_rgb(0x2a, 0x2a, 0x2a);
/// The node at the code editor's cursor (#163): a dashed ring just outside
/// the node, light grey, so it never reads as the amber selection.
pub const CURSOR: Color32 = Color32::from_rgb(0xe0, 0xe0, 0xe0);

// The node canvas ("modern console", after n8n): a near-black field with a
// faint dot grid, dark-grey rounded nodes with a thin border.
pub const CANVAS_BG: Color32 = Color32::from_rgb(0x08, 0x08, 0x08);
pub const CANVAS_DOT: Color32 = Color32::from_rgb(0x2c, 0x2c, 0x2c);
pub const NODE_FILL: Color32 = Color32::from_rgb(0x1a, 0x1a, 0x1a);
pub const NODE_BORDER: Color32 = Color32::from_rgb(0x36, 0x36, 0x36);
/// A hovered node's border, and a node a wire is being dragged from or onto
/// (#142): a lighter grey, so amber on the canvas always means selected.
pub const NODE_HOVER: Color32 = Color32::from_rgb(0x80, 0x80, 0x80);
pub const PORT: Color32 = Color32::from_rgb(0x5a, 0x5a, 0x5a);

/// The stripe on a block node's left edge.
pub const BLOCK: Color32 = Color32::from_rgb(0x5f, 0x87, 0xaf);

/// The stripe on a `pass` node's left edge, and the badge on nodes that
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

// Spacing (#156), in points. Every gap, margin and padding in the panes,
// bars, dialogs and overlays comes from these, so the UI keeps one rhythm.
// The canvas has its own geometry in canvas units (`canvas.rs`), which zooms.

/// Between lines of one list; inside tight chips.
pub const GAP_XS: f32 = 2.0;
/// Between a label and its control; between rows of a form.
pub const GAP_S: f32 = 4.0;
/// Between adjacent controls and buttons; before a footer note.
pub const GAP_M: f32 = 8.0;
/// Between sections of a dialog.
pub const GAP_L: f32 = 12.0;
/// From a pane's border to its content, left, right and bottom.
pub const PAD_PANE: f32 = 8.0;
/// From the window's edge to the menu bar's and the status line's content.
pub const PAD_BAR: f32 = 8.0;
/// From a modal dialog's border to its content.
pub const PAD_DIALOG: f32 = 14.0;
/// From a popup's border (menus, tooltips, toasts, the palette) to its content.
pub const PAD_POPUP: f32 = 8.0;
/// Inside a button, around its text.
pub const PAD_BUTTON: egui::Vec2 = vec2(8.0, 2.0);
/// The height of a control (button, field, checkbox, slider) and of a menu row.
pub const ROW_H: f32 = 20.0;
/// Indent of a nested list (help groups, tree rows).
pub const INDENT: f32 = 16.0;
/// The menu bar's padding above and below its text row.
pub const BAR_PAD_Y: f32 = 5.0;
/// The status line's padding above and below its text row.
pub const STATUS_PAD_Y: f32 = 4.0;

/// `v` on every side as a `Margin` (egui margins are whole pixels).
pub fn margin(v: f32) -> egui::Margin {
    egui::Margin::same(v as i8)
}

/// `x` left and right, `y` top and bottom, as a `Margin`.
pub fn margin2(x: f32, y: f32) -> egui::Margin {
    egui::Margin::symmetric(x as i8, y as i8)
}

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
        // The spacing tokens, once, for every widget egui lays out.
        let sp = &mut s.spacing;
        sp.item_spacing = vec2(GAP_M, GAP_XS);
        sp.button_padding = PAD_BUTTON;
        sp.interact_size.y = ROW_H;
        sp.indent = INDENT;
        sp.icon_spacing = GAP_S;
        sp.menu_margin = margin(PAD_POPUP);
        sp.window_margin = margin(PAD_DIALOG);
        sp.menu_spacing = GAP_XS;
        sp.slider_rail_height = 2.0;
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
        // A hovered, focused (keyboard) or pressed entry and an open menu's
        // title get the row fill (#163). Menus drop the button stroke and
        // lay entries out full width, so the fill is the whole row.
        v.widgets.hovered.weak_bg_fill = HOVER;
        v.widgets.active.weak_bg_fill = HOVER;
        v.widgets.open.weak_bg_fill = HOVER;
    });
}

/// Reserve the slot for a row's highlight before drawing the row, so the
/// fill goes under its text: pass the slot to [`highlight_row`].
pub fn row_slot(ui: &Ui) -> egui::layers::ShapeIdx {
    ui.painter().add(egui::Shape::Noop)
}

/// Fill `slot` (from [`row_slot`]) with the [`HOVER`] highlight behind
/// `row` (#163): the palette and the code completion list highlight their
/// selected row as menus do. `full` widens it to the whole of `ui`.
pub fn highlight_row(ui: &Ui, slot: egui::layers::ShapeIdx, row: Rect, full: bool) {
    let r = if full {
        Rect::from_x_y_ranges(ui.max_rect().x_range(), row.y_range())
    } else {
        row
    };
    ui.painter()
        .set(slot, egui::Shape::rect_filled(r, CornerRadius::ZERO, HOVER));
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
    let top = rect.top() + half + GAP_S;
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
    // The info goes only where it clears the title by a character, so a
    // narrow pane never draws one over the other (#156).
    let title_end = frame.left() + ch + (title.chars().count() as f32 + 2.0) * ch;
    let w = (info.chars().count() as f32 + 2.0) * ch;
    if !info.is_empty() && frame.right() - ch - w >= title_end + ch {
        inset(
            &p,
            pos2(frame.right() - ch - w, top),
            &format!(" {info} "),
            DIM,
        );
    }
    // The title is cut into the top border, so content starts half a row
    // below the border plus a gap; the other sides get the pane padding.
    let inner = frame
        .shrink2(vec2(PAD_PANE, 0.0))
        .with_min_y(top + row_height(ui) * 0.5 + GAP_S)
        .with_max_y(frame.bottom() - PAD_PANE);
    let mut child = ui.new_child(UiBuilder::new().max_rect(inner));
    child.set_clip_rect(inner);
    add(&mut child)
}

/// The frame of a modal dialog (Export, confirmations, help): the panel
/// fill, an accent border and the dialog padding.
pub fn dialog_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(PANEL)
        .stroke(Stroke::new(1.0, ACCENT))
        .inner_margin(margin(PAD_DIALOG))
}

/// The space kept between a dialog's frame and each side of the window
/// (#193).
pub const DIALOG_MARGIN: f32 = GAP_L;

/// How wide a dialog's contents may be, inside a frame padded by `pad`, for
/// the frame to fit a window `window` wide with [`DIALOG_MARGIN`] each side
/// (#193).
pub fn dialog_room(window: f32, pad: f32) -> f32 {
    (window - 2.0 * (pad + DIALOG_MARGIN + 1.0)).max(0.0)
}

/// The characters a dialog needs for `lines` on one row each, with one to
/// spare: the width to pass [`fit_dialog`] (#203).
pub fn line_cols(lines: &[&str]) -> f32 {
    lines.iter().map(|l| l.chars().count()).max().unwrap_or(0) as f32 + 1.0
}

/// Caps a dialog's contents at `cols` characters, or at [`dialog_room`] on a
/// window too narrow for that, so long labels wrap instead of pushing the
/// frame off screen (#193) and a small dialog stays small on a wide window
/// rather than stretching to the cap (#203). Returns the cap.
pub fn fit_dialog(ui: &mut Ui, pad: f32, cols: f32) -> f32 {
    let room = dialog_room(ui.ctx().content_rect().width(), pad);
    let w = room.min(cols * char_width(ui));
    ui.set_max_width(w);
    w
}

/// The fewest characters a [`key_row`]'s text column keeps; with less room
/// the text goes under its key.
const KEY_ROW_MIN_TEXT: f32 = 24.0;

/// One row of a two-column list (the `?` help, the command palette): `key`
/// in a column `key_w` wide, `text` wrapped in the rest, so a long text never
/// widens the dialog and every row's text starts at the same x (#193). In a
/// dialog too narrow for both columns, the text wraps under its key.
pub fn key_row(ui: &mut Ui, key: egui::RichText, key_w: f32, text: egui::RichText) -> Rect {
    let narrow = ui.available_width() - key_w < KEY_ROW_MIN_TEXT * char_width(ui);
    let text = egui::Label::new(text).wrap();
    let key = egui::Label::new(key).extend();
    if narrow {
        ui.vertical(|ui| {
            ui.add(key);
            ui.horizontal_top(|ui| {
                ui.add_space(INDENT);
                ui.vertical(|ui| ui.add(text));
            });
        })
        .response
        .rect
    } else {
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                vec2(key_w, ROW_H),
                egui::Layout::left_to_right(egui::Align::TOP),
                |ui| {
                    ui.set_min_width(key_w);
                    ui.add(key);
                },
            );
            ui.vertical(|ui| ui.add(text));
        })
        .response
        .rect
    }
}

/// The frame of a popup or overlay (the palette, the add-node list, node
/// editors, toasts): as a dialog, with the tighter popup padding.
pub fn popup_frame(stroke: Color32) -> egui::Frame {
    egui::Frame::NONE
        .fill(PANEL)
        .stroke(Stroke::new(1.0, stroke))
        .inner_margin(margin(PAD_POPUP))
}

/// A dialog's title and the rule under it, then a section gap.
pub fn dialog_title(ui: &mut Ui, title: &str) {
    ui.colored_label(ACCENT, title);
    rule(ui);
}

/// A horizontal rule as wide as the dialog, with a small gap on each side.
pub fn rule(ui: &mut Ui) {
    ui.add_space(GAP_XS);
    let w = ui.available_width();
    let (r, _) = ui.allocate_exact_size(vec2(w, 1.0), egui::Sense::hover());
    ui.painter()
        .hline(r.x_range(), r.center().y, Stroke::new(1.0, BORDER));
    ui.add_space(GAP_S);
}

/// A dialog's footer: a section gap, then `add`'s buttons laid out from the
/// right edge of what the dialog holds so far (so add the primary button
/// first: it ends up rightmost). Measuring the content, not the space left,
/// keeps an auto-sized dialog from growing to the window's width.
pub fn footer<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.add_space(GAP_L);
    let w = ui.min_rect().width().max(ui.spacing().interact_size.x);
    ui.allocate_ui_with_layout(
        vec2(w, ROW_H),
        egui::Layout::right_to_left(egui::Align::Center),
        add,
    )
    .inner
}

/// The dialog's primary button: accent text on a dim accent fill, so it
/// stands apart from the others in the footer.
pub fn primary(text: &str) -> egui::Button<'static> {
    egui::Button::new(egui::RichText::new(text.to_string()).color(ACCENT))
        .fill(Color32::from_rgb(0x2a, 0x20, 0x08))
        .stroke(Stroke::new(1.0, ACCENT))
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
    fn dialog_room_keeps_a_margin() {
        assert_eq!(
            dialog_room(700.0, PAD_DIALOG),
            700.0 - 2.0 * (PAD_DIALOG + DIALOG_MARGIN + 1.0)
        );
        assert_eq!(dialog_room(10.0, PAD_DIALOG), 0.0);
    }

    /// Key rows in a column `w` wide: each row's rect, and the left edge of
    /// each text (by its first word).
    fn key_rows(w: f32, rows: &[(&str, &str)]) -> (Vec<Rect>, Vec<f32>) {
        let ctx = egui::Context::default();
        apply(&ctx);
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(2000.0, 2000.0))),
            ..Default::default()
        };
        let mut rects = Vec::new();
        let mut out = ctx.run_ui(raw, |ui| {
            ui.set_max_width(w);
            let cw = char_width(ui);
            for (k, t) in rows {
                rects.push(key_row(
                    ui,
                    egui::RichText::new(*k),
                    10.0 * cw,
                    egui::RichText::new(*t),
                ));
            }
        });
        out.textures_delta.clear();
        let mut xs = Vec::new();
        for (_, t) in rows {
            let first = t.split(' ').next().unwrap();
            let x = out.shapes.iter().find_map(|c| match &c.shape {
                egui::Shape::Text(s) if s.galley.text().starts_with(first) => Some(s.pos.x),
                _ => None,
            });
            xs.push(x.expect("the text was drawn"));
        }
        (rects, xs)
    }

    #[test]
    fn key_rows_wrap_their_text_in_its_own_column() {
        let long = "alpha ".repeat(60);
        let rows = [("a", "short"), ("abcdef", long.trim()), ("x / y", "beta")];
        let (rects, xs) = key_rows(400.0, &rows);
        for r in &rects {
            assert!(r.width() <= 400.5, "{r:?}");
        }
        // Every text starts at the same x, past the key column.
        assert!(xs.iter().all(|x| (x - xs[0]).abs() < 0.5), "{xs:?}");
        assert!(xs[0] > rects[0].left() + 50.0, "{xs:?}");
        // The long one wraps onto more rows than the short ones.
        assert!(rects[1].height() > 2.0 * rects[0].height(), "{rects:?}");
    }

    #[test]
    fn key_rows_put_the_text_under_the_key_when_too_narrow() {
        let (rects, xs) = key_rows(150.0, &[("abcdef", "some words here")]);
        assert!(rects[0].width() <= 150.5, "{rects:?}");
        assert!(xs[0] < rects[0].left() + 50.0, "{xs:?}");
    }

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
