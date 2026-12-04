//! The node canvas: a pannable, zoomable field of node boxes joined by bezier
//! wires, styled as a "modern console" after n8n.
//!
//! The pure parts (the [`View`] transform, [`layout`], [`hit`], [`bounds`],
//! port geometry) are separate from the egui drawing and input handling in
//! [`Canvas::show`]. Positions live in canvas units, where one unit is one
//! screen pixel at 100% zoom.
//!
//! Block, call and expression nodes ([`Node::has_rows`], #85) have a header
//! with their name and one row per port below it: inputs on the left,
//! outputs on the right, each coloured by its type ([`theme::type_color`]).
//! A call node has a row per parameter of its function; an expression node
//! a row per name it reads. `param`, `out` and `uv` nodes are compact, with
//! at most one input and one output port.
//!
//! Wiring (#11, #85): dragging from an output port shows, for every input
//! row, whether the wire may be dropped there (compatible ports are ringed,
//! incompatible ones dimmed); the app decides by checking the edit
//! ([`crate::ports`], [`crate::args`]). Dropping on a block input rewrites
//! its binding, on a call row that argument, on an expression row every
//! reference to that name. The whole row counts, not just its port dot
//! ([`input_row`], #141). Dropping on an expression node's header or an
//! `out` node's body uses the M5 rules ([`crate::wiring`]); dropping on empty canvas opens the
//! add-node palette from that port, there (#86).
//!
//! Wiring from inputs (#46): dragging from an empty input (or a plain node's
//! input) pulls a new wire out of it; outputs are then ringed or dimmed the
//! same way, and dropping on one connects it. Dragging from a wired block
//! input picks up the wire's end: dropped on empty canvas it disconnects
//! (the input reverts by the #11 rules), dropped on another input it moves
//! there. Esc cancels any wire drag.
//!
//! Literal inputs (#12, #85): a block input or call argument bound to a
//! number or `#rrggbb` literal is drawn as an editable widget in its row
//! ([`crate::widgets`]): a drag-value, a drag-value per component of a
//! `vec2`/`vec3`/`vec4` literal (#173) or a colour swatch; an enum argument
//! is a dropdown. An omitted argument shows its
//! default the same way, dimmed. Any other argument is a read-only chip. A
//! click types into a value and a drag scrubs it; Tab moves to the next
//! value (#86). The widget takes its own input, so using it
//! never moves a node or pans; it is still a drop target for wires (as is
//! the rest of its row). Below
//! [`crate::widgets::MIN_ZOOM`] widgets are plain text again.
//!
//! A statement's position comes from its `#[pos(x, y)]` attribute when it has
//! one ([`pins`]); moving nodes asks the app to write those attributes
//! ([`Output::place`]). Other nodes are auto-laid-out and keep that position
//! for the session.

use std::collections::{HashMap, HashSet};

use egui::epaint::CubicBezierShape;
use egui::{
    Align2, Color32, CornerRadius, CursorIcon, FontFamily, FontId, Id, Key, LayerId, Mesh,
    Modifiers, Painter, PointerButton, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Ui, Vec2,
    pos2, vec2,
};
use isoline_lang::Compiled;
use isoline_lang::ast::{File, StmtKind};

use crate::graph::{Binding, Edge, Graph, Node, Port};
use crate::palette;
use crate::placement::{self, GRID};
use crate::theme::{
    self, ACCENT, CANVAS_BG, CANVAS_DOT, DIM, ERROR, NODE_BORDER, NODE_FILL, OK, PANEL, TEXT,
    WARNING,
};
use crate::widgets::{self, Lit};
pub use isoline_edit::actions::{Wire, can_connect, remove_wire};
pub use isoline_edit::graph::{ERROR_KIND, NodeKey, key, source_label, transient_key};
pub use isoline_edit::instances::takes_implicit;

pub const MIN_ZOOM: f32 = 0.25;
pub const MAX_ZOOM: f32 = 2.0;
/// Height of a compact (non-block) node.
const NODE_H: f32 = 32.0;
/// Height of a block's header row, above its port rows.
const HEADER_H: f32 = 30.0;
/// Height of one port row in a block.
const PORT_ROW: f32 = 20.0;
/// Space under a block's last port row.
const BODY_PAD: f32 = 6.0;
/// Largest distance between the ports of a collapsed block.
const COLLAPSED_STEP: f32 = 8.0;
const MIN_NODE_W: f32 = 96.0;
const PAD: f32 = 12.0;
const STRIPE: f32 = 3.0;
const RADIUS: f32 = 7.0;
/// The least gap between a node and its subtitle (screen pixels): clear of
/// the cursor ring (#163), [`theme::GAP_S`] out and 1.5 wide.
const SUBTITLE_MIN_GAP: f32 = 7.0;
/// The error dot's centre, from a node's right edge.
const DOT_X: f32 = 9.0;
/// The multi-pass badge (#163): its size, and the gap between it and the
/// error dot's place on its right.
const BADGE_W: f32 = 14.0;
const BADGE_H: f32 = 12.0;
const BADGE_RIGHT: f32 = 18.0;
/// The gap between the title and the badge.
const BADGE_GAP: f32 = 6.0;
pub const PORT_R: f32 = 4.5;
/// Radius of the `+` beside a hovered output port (screen pixels).
const PLUS_R: f32 = 7.0;
/// Horizontal space between auto-layout columns.
const COL_GAP: f32 = 72.0;
/// Vertical pitch of auto-layout rows of compact nodes (box, subtitle and a
/// gap); taller nodes push the rest of their column down.
const ROW_PITCH: f32 = 72.0;
/// Margin around the nodes when fitting them in view (screen pixels).
const FIT_MARGIN: f32 = 48.0;
/// Longest binding text shown on a block input before it is cut with `…`.
const BINDING_CHARS: usize = 12;
/// Width of a number widget, in characters.
const NUMBER_CHARS: f32 = 9.0;
/// Width of a colour swatch, in characters.
const SWATCH_CHARS: f32 = 3.0;
/// Width of one component field of a vector widget, in characters (#173).
const COMP_CHARS: f32 = 6.0;
/// Height of a node's swatch strip (its colour literals, #50).
const STRIP_H: f32 = 18.0;
/// Width of a swatch in the strip, and the gap after it (canvas units).
const STRIP_SWATCH: f32 = 18.0;
const STRIP_GAP: f32 = 4.0;
/// How close the pointer must be to a wire to pick it (screen pixels).
const WIRE_SLOP: f32 = 5.0;
/// Fill of an inline widget.
const WIDGET_FILL: Color32 = Color32::from_rgb(0x24, 0x24, 0x24);

/// A wire, by its ends, so a selection survives the graph being rebuilt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WireKey {
    pub from: NodeKey,
    pub out: usize,
    pub to: NodeKey,
    pub input: usize,
}

pub fn wire_key(nodes: &[Node], e: &Edge) -> WireKey {
    WireKey {
        from: key(&nodes[e.from]),
        out: e.out,
        to: key(&nodes[e.to]),
        input: e.input,
    }
}

/// The index of the edge `k` names in `g`, if it is still there.
pub fn find_wire(g: &Graph, k: &WireKey) -> Option<usize> {
    g.edges.iter().position(|e| wire_key(&g.nodes, e) == *k)
}

/// How far `p` is from the polyline `pts`.
pub fn polyline_distance(pts: &[Pos2], p: Pos2) -> f32 {
    match pts {
        [] => f32::INFINITY,
        [a] => a.distance(p),
        _ => pts
            .windows(2)
            .map(|w| {
                let (a, b) = (w[0], w[1]);
                let ab = b - a;
                let t = if ab.length_sq() > 0.0 {
                    ((p - a).dot(ab) / ab.length_sq()).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                (a + ab * t).distance(p)
            })
            .fold(f32::INFINITY, f32::min),
    }
}

/// The wire (an index into `paths`, each a wire's polyline on screen)
/// nearest `p`, if one is within `tolerance` pixels.
pub fn nearest_wire(paths: &[Vec<Pos2>], p: Pos2, tolerance: f32) -> Option<usize> {
    paths
        .iter()
        .enumerate()
        .map(|(i, pts)| (i, polyline_distance(pts, p)))
        .filter(|&(_, d)| d <= tolerance)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

/// Pan and zoom: `screen = origin + pan + canvas * zoom`, where `origin` is
/// the top-left corner of the canvas area on screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub pan: Vec2,
    pub zoom: f32,
}

impl Default for View {
    fn default() -> View {
        View {
            pan: Vec2::ZERO,
            zoom: 1.0,
        }
    }
}

impl View {
    pub fn to_screen(self, origin: Pos2, p: Pos2) -> Pos2 {
        origin + self.pan + p.to_vec2() * self.zoom
    }

    pub fn to_canvas(self, origin: Pos2, s: Pos2) -> Pos2 {
        ((s - origin - self.pan) / self.zoom).to_pos2()
    }

    pub fn rect_to_screen(self, origin: Pos2, r: Rect) -> Rect {
        Rect::from_min_max(self.to_screen(origin, r.min), self.to_screen(origin, r.max))
    }

    /// Multiply the zoom by `factor` (clamped), keeping the canvas point under
    /// the screen point `at` where it is.
    pub fn zoom_around(&mut self, origin: Pos2, at: Pos2, factor: f32) {
        let c = self.to_canvas(origin, at);
        self.zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        self.pan = at - origin - c.to_vec2() * self.zoom;
    }

    /// The view that centres `bounds` (canvas units) in `viewport` (screen),
    /// zoomed to fit with `margin` pixels to spare, but never above 100%.
    pub fn fit(bounds: Rect, viewport: Rect, margin: f32) -> View {
        let avail = (viewport.size() - Vec2::splat(2.0 * margin)).max(Vec2::splat(1.0));
        let zoom = (avail.x / bounds.width().max(1.0))
            .min(avail.y / bounds.height().max(1.0))
            .clamp(MIN_ZOOM, 1.0);
        View {
            pan: viewport.center() - viewport.min - bounds.center().to_vec2() * zoom,
            zoom,
        }
    }
}

/// Positions written in the source: every statement with a well-formed
/// `#[pos(x, y)]`, and every error item whose attributes parsed and carry one.
pub fn pins(file: &File) -> HashMap<NodeKey, Pos2> {
    let stmts = file
        .stmts
        .iter()
        .filter(|s| !matches!(s.kind, StmtKind::Set | StmtKind::Fn))
        .filter_map(|s| {
            let (x, y) = placement::read_pos(s)?;
            let k = NodeKey {
                name: s.name.name.clone(),
                kind: s.kind.keyword(),
            };
            Some((k, pos2(x as f32, y as f32)))
        });
    let errors = file.errors.iter().filter_map(|e| {
        let (x, y) = placement::read_pos_attrs(&e.attrs)?;
        let k = NodeKey {
            name: crate::graph::broken_name(e),
            kind: ERROR_KIND,
        };
        Some((k, pos2(x as f32, y as f32)))
    });
    stmts.chain(errors).collect()
}

/// The statement a node key refers to: for an error node, its index past
/// the statements (see [`Node::stmt`]).
pub fn stmt_of(file: &File, k: &NodeKey) -> Option<usize> {
    if k.kind == ERROR_KIND {
        return file
            .errors
            .iter()
            .position(|e| crate::graph::broken_name(e) == k.name)
            .map(|j| file.stmts.len() + j);
    }
    file.stmts.iter().position(|s| {
        !matches!(s.kind, StmtKind::Set | StmtKind::Fn)
            && s.name.name == k.name
            && s.kind.keyword() == k.kind
    })
}

/// A path row's right-click menu (#99): choose a file, and make the path
/// relative or absolute, whichever applies. *Make relative* is disabled,
/// with the reason, for an unsaved graph or a file on another volume.
fn path_menu(
    ui: &mut Ui,
    cur: &str,
    (i, k): (usize, usize),
    graph_dir: Option<&str>,
    out: &mut Output,
) {
    use isoline_lang::paths::{self, Mode};
    widgets::menu_keys(ui);
    if ui.button("choose file…").clicked() {
        out.path_pick = Some((i, k));
        ui.close();
    }
    if paths::is_absolute(cur) {
        let why = match graph_dir {
            None => Some("save the graph first"),
            Some(d) if paths::relative(cur, d).is_none() => Some("the file is on another volume"),
            Some(_) => None,
        };
        let b = ui.add_enabled(why.is_none(), egui::Button::new("make relative"));
        let b = match why {
            Some(w) => b.on_disabled_hover_text(w),
            None => b,
        };
        if b.clicked() {
            out.path_convert = Some((i, k, Mode::Relative));
            ui.close();
        }
    } else if ui.button("make absolute").clicked() {
        out.path_convert = Some((i, k, Mode::Absolute));
        ui.close();
    }
}

/// Width of a path row's widget (#99), in characters: the file name and
/// its `…` button.
const PATH_CHARS: f32 = 18.0;

/// The last part of a path (`art/rock.png` → `rock.png`).
fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// The path row (node, input) of `widgets` (node, input, screen rectangle)
/// under `at`, if any: `is_path` says which rows take a path (#99, #119).
fn path_row_at(
    widgets: &[(usize, usize, Rect)],
    at: Pos2,
    is_path: impl Fn(usize, usize) -> bool,
) -> Option<(usize, usize)> {
    widgets
        .iter()
        .find(|&&(i, k, r)| r.contains(at) && is_path(i, k))
        .map(|&(i, k, _)| (i, k))
}

/// `text` cut to `max` characters, starting with `…` when cut, so its end
/// shows (#119).
fn cut_start(text: &str, max: usize) -> String {
    let n = text.chars().count();
    if n <= max {
        text.to_string()
    } else {
        let keep = max.saturating_sub(1);
        std::iter::once('…')
            .chain(text.chars().skip(n - keep))
            .collect()
    }
}

/// `text` cut to `max` characters, ending in `…` when cut.
fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        let mut s: String = text.chars().take(max.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

/// The binding text shown after an input's name, e.g. ` = 0.004`: a block
/// input's expression, an argument's chip or an omitted argument's default;
/// for a new node's unwired shape or field input, only a muted hint of what
/// it takes ([`placeholder_hint`], #191).
pub fn binding_label(p: &Port) -> Option<String> {
    match &p.binding {
        Binding::Expr(t) | Binding::Chip(t) | Binding::Default(t) => {
            Some(format!(" = {}", cut(t, BINDING_CHARS)))
        }
        Binding::Placeholder(_) => Some(format!(" {}", placeholder_hint(p))),
        _ => None,
    }
}

/// What an empty placeholder input takes (#191): `shape` for an `sdf`
/// input, `field` for a generic field.
pub fn placeholder_hint(p: &Port) -> &'static str {
    if p.ty == Some(isoline_core::Type::Sdf) {
        "shape"
    } else {
        "field"
    }
}

/// The value an input's widget shows: its literal, or an omitted
/// argument's default (#85).
fn value_text(p: &Port) -> Option<&str> {
    match &p.binding {
        Binding::Expr(t) | Binding::Default(t) => Some(t),
        _ => None,
    }
}

/// The literal an inline widget edits for this input, if it has one.
pub fn widget_lit(p: &Port) -> Option<Lit> {
    if !p.options.is_empty() {
        return None;
    }
    widgets::parse(value_text(p)?, p.ty)
}

/// The choice an enum argument's dropdown shows (#85), if the input is one.
pub fn widget_choice(p: &Port) -> Option<&str> {
    let t = value_text(p)?;
    p.options.contains(&t).then_some(t)
}

/// How a value field shows constant expression value `v` (#177): rounded
/// to five decimals (`tau / 4` → `1.5708`).
pub fn constant_text(v: f64) -> String {
    widgets::format_float(v, 1e-5)
}

/// Width of the widget for `lit`, in characters.
fn widget_chars(lit: Lit) -> f32 {
    match lit {
        Lit::Color(..) => SWATCH_CHARS,
        Lit::Vec(n, _) => n as f32 * COMP_CHARS,
        _ => NUMBER_CHARS,
    }
}

/// Width of input `p`'s widget in characters: a literal's, or a dropdown
/// as wide as its longest choice and its arrow.
fn port_widget_chars(p: &Port) -> Option<f32> {
    if p.path.is_some() {
        return p.path_value().map(|_| PATH_CHARS);
    }
    match widget_lit(p) {
        Some(lit) => Some(widget_chars(lit)),
        None => widget_choice(p).map(|_| {
            p.options
                .iter()
                .map(|o| o.chars().count())
                .max()
                .unwrap_or(0) as f32
                + 3.0
        }),
    }
}

/// Whether input `p` shows a value after its name: a widget, an expression
/// chip or a binding's text.
fn has_value(p: &Port) -> bool {
    port_widget_chars(p).is_some() || binding_label(p).is_some()
}

/// The column, in characters from where the input names start, at which
/// every input row's value (widget, chip or binding text) starts (#156): one
/// past the longest name of an input that shows a value, so the values line
/// up down the node.
pub fn value_col(n: &Node) -> f32 {
    n.inputs
        .iter()
        .filter(|p| has_value(p))
        .map(|p| p.name.chars().count())
        .max()
        .unwrap_or(0) as f32
        + 1.0
}

/// Where the widget of input `k` of `n` sits on its rectangle `r` (canvas
/// units); `pch` is the port font's advance at 100%. `None` unless the
/// input is bound to a widget literal or an enum choice.
pub fn widget_rect(n: &Node, r: Rect, k: usize, pch: f32) -> Option<Rect> {
    if !n.has_rows() || n.collapsed {
        return None;
    }
    let p = n.inputs.get(k)?;
    let chars = port_widget_chars(p)?;
    let x = r.left() + STRIPE + PAD + value_col(n) * pch;
    let y = in_port(n, r, k, 1.0).y;
    Some(Rect::from_min_max(
        pos2(x, y - PORT_ROW * 0.5 + 2.0),
        pos2(x + chars * pch, y + PORT_ROW * 0.5 - 2.0),
    ))
}

/// The input of node `n` (rectangle `r`, canvas units) whose row contains
/// `p` (#141): the whole row across the node, its name, widget or chip, so a
/// wire may be dropped anywhere on the row as on its port. Only expanded
/// nodes with rows (blocks, calls, expressions) have input rows.
pub fn input_row(n: &Node, r: Rect, p: Pos2) -> Option<usize> {
    if !n.has_rows() || n.collapsed || p.x < r.left() || p.x > r.right() {
        return None;
    }
    (0..n.inputs.len()).find(|&k| {
        let y = in_port(n, r, k, 1.0).y;
        (y - PORT_ROW * 0.5..y + PORT_ROW * 0.5).contains(&p.y)
    })
}

/// Number of port rows in a node with rows (0 for compact and collapsed
/// nodes).
pub fn port_rows(n: &Node) -> usize {
    if n.has_rows() && !n.collapsed {
        n.inputs.len().max(n.outputs.len())
    } else {
        0
    }
}

/// Canvas units right of a node's title: the padding, or the multi-pass
/// badge's slot and the error dot's place (#163), so the badge never sits on
/// the name.
fn title_right(n: &Node) -> f32 {
    if let Some(o) = &n.out {
        // An `out`'s size readout and export eye (#152, #215).
        let readout = size_readout(o).chars().count() as f32 * SIZE_CH;
        return BADGE_GAP + readout + BADGE_GAP + EYE_W + eye_right(n);
    }
    if n.multipass.is_empty() {
        PAD
    } else {
        BADGE_GAP + BADGE_W + BADGE_RIGHT
    }
}

/// The export eye's width and height on an `out` node's header (#152).
const EYE_W: f32 = 16.0;
const EYE_H: f32 = 10.0;
/// The canvas units per character the size readout is given (#215): the
/// subtitle font's advance, rounded up.
const SIZE_CH: f32 = 7.0;

/// An `out`'s size readout (#215): its own size (`512²`, `2048×1024`), or
/// `auto` for the bake size, as a pass's `res=auto`.
pub fn size_readout(o: &isoline_lang::outputs::OutSettings) -> String {
    match o.size {
        Some((w, h)) if w == h => format!("{w}²"),
        Some((w, h)) => format!("{w}×{h}"),
        None => "auto".into(),
    }
}

/// Canvas units from a node's right edge to its eye's: the multi-pass
/// badge's place, or left of the badge when it has one.
fn eye_right(n: &Node) -> f32 {
    if n.multipass.is_empty() {
        BADGE_RIGHT
    } else {
        BADGE_RIGHT + BADGE_W + BADGE_GAP
    }
}

/// Where an `out` node's export eye goes on its screen rect `r` at zoom
/// `z` (#152): in the title band. `None` on other nodes.
pub fn eye_rect(n: &Node, r: Rect, z: f32) -> Option<Rect> {
    n.out.as_ref()?;
    let cy = r.top() + title_band(n) * 0.5 * z;
    let right = r.right() - eye_right(n) * z;
    Some(Rect::from_min_max(
        pos2(right - EYE_W * z, cy - EYE_H * 0.5 * z),
        pos2(right, cy + EYE_H * 0.5 * z),
    ))
}

/// Where its size readout goes (#215): left of the eye, as tall as the
/// band's text.
pub fn size_rect(n: &Node, r: Rect, z: f32) -> Option<Rect> {
    let e = eye_rect(n, r, z)?;
    let w = size_readout(n.out.as_ref()?).chars().count() as f32 * SIZE_CH * z;
    let right = e.left() - BADGE_GAP * z;
    Some(Rect::from_min_max(
        pos2(right - w, e.center().y - 7.0 * z),
        pos2(right, e.center().y + 7.0 * z),
    ))
}

/// The export eye in `b` (#152): open when the output is exported, shut
/// and struck through when it is preview-only.
pub(crate) fn draw_eye(painter: &egui::Painter, b: Rect, on: bool, hot: bool, z: f32) {
    let c = match (on, hot) {
        (_, true) => ACCENT,
        (true, false) => OK,
        (false, false) => DIM,
    };
    let w = (1.2 * z).max(1.0);
    let (cx, cy) = (b.center().x, b.center().y);
    let (hw, hh) = (b.width() * 0.5, b.height() * 0.5);
    // An almond: two arcs meeting at the corners.
    let arc = |sign: f32| -> Vec<Pos2> {
        (0..=12)
            .map(|k| {
                let t = k as f32 / 12.0;
                let x = -1.0 + 2.0 * t;
                pos2(cx + x * hw, cy + sign * hh * (1.0 - x * x))
            })
            .collect()
    };
    let mut almond = arc(-1.0);
    almond.extend(arc(1.0).into_iter().rev().skip(1));
    painter.add(egui::Shape::closed_line(almond, Stroke::new(w, c)));
    if on {
        painter.circle_filled(b.center(), hh * 0.55, c);
    } else {
        painter.line_segment(
            [pos2(cx - hw * 0.8, cy + hh), pos2(cx + hw * 0.8, cy - hh)],
            Stroke::new(w, c),
        );
    }
}

/// Screen width the title of `n` may take on its rectangle `r` at zoom `z`.
fn title_room(n: &Node, r: Rect, z: f32) -> f32 {
    r.width() - (STRIPE + PAD + title_right(n)) * z
}

/// `name` as drawn in `room` screen pixels of a monospace font `ch` wide:
/// cut with `…` when it does not fit.
fn fit_name(name: &str, room: f32, ch: f32) -> std::borrow::Cow<'_, str> {
    let n = name.chars().count();
    let fits = ((room + 0.5) / ch.max(0.1)).floor().max(0.0) as usize;
    if n <= fits {
        return name.into();
    }
    let keep = fits.saturating_sub(1);
    format!("{}…", name.chars().take(keep).collect::<String>()).into()
}

/// Where the multi-pass badge of `n` goes on its screen rectangle `r` at
/// zoom `z`: in the title band, left of the error dot's place. `None`
/// without multi-pass calls.
fn badge_rect(n: &Node, r: Rect, z: f32) -> Option<Rect> {
    if n.multipass.is_empty() {
        return None;
    }
    let cy = r.top() + title_band(n) * 0.5 * z;
    let right = r.right() - BADGE_RIGHT * z;
    Some(Rect::from_min_max(
        pos2(right - BADGE_W * z, cy - BADGE_H * 0.5 * z),
        pos2(right, cy + BADGE_H * 0.5 * z),
    ))
}

/// The multi-pass badge in `b` (#163): two stacked squares, a layer baked
/// on a grid, in the pass colour.
fn draw_badge(painter: &egui::Painter, b: Rect, z: f32) {
    let s = b.height() * 0.78;
    let cr = CornerRadius::same((2.0 * z).clamp(1.0, 255.0) as u8);
    let back = Rect::from_min_size(pos2(b.right() - s, b.top()), vec2(s, s));
    let front = Rect::from_min_size(pos2(b.left(), b.bottom() - s), vec2(s, s));
    let w = (1.2 * z).max(1.0);
    painter.rect_stroke(back, cr, Stroke::new(w, theme::PASS), StrokeKind::Inside);
    painter.rect(
        front,
        cr,
        theme::PASS,
        Stroke::new(w, NODE_FILL),
        StrokeKind::Outside,
    );
}

/// A node's outline and rings (screen space), drawn with the node and again
/// over its inline widgets (#176), so a value field never hides them.
#[derive(Clone, Copy, Debug)]
struct NodeMark {
    rect: Rect,
    radius: u8,
    /// The border, when it marks something (selection, hover, a drop or an
    /// error); `None` for the plain border, drawn once.
    border: Option<Stroke>,
    /// An inner error border under a selection or hover border.
    error: bool,
    /// The code cursor's ring (#163).
    ring: bool,
}

impl NodeMark {
    /// Paint the mark; `with_node` also paints the plain border, drawn
    /// with the node's body only.
    fn paint(&self, painter: &Painter, with_node: bool) {
        let (r, radius) = (self.rect, self.radius);
        let border = match self.border {
            Some(b) => Some(b),
            None if with_node => Some(Stroke::new(1.0, NODE_BORDER)),
            None => None,
        };
        if let Some(b) = border {
            painter.rect_stroke(r, CornerRadius::same(radius), b, StrokeKind::Inside);
            if self.error {
                painter.rect_stroke(
                    r.shrink(b.width),
                    CornerRadius::same(radius.saturating_sub(b.width as u8)),
                    Stroke::new(1.5, ERROR),
                    StrokeKind::Inside,
                );
            }
        }
        if self.ring {
            cursor_ring(painter, r, radius);
        }
    }
}

/// The ring around the node at the code cursor (#163): dashed, light,
/// a small gap outside the node `r` (screen space, corner radius `radius`).
fn cursor_ring(painter: &egui::Painter, r: Rect, radius: u8) {
    use egui::epaint::{RoundedRect, tessellator::path};
    let ring = r.expand(theme::GAP_S);
    let mut pts = Vec::new();
    path::rounded_rectangle(
        &mut pts,
        RoundedRect::new(ring, CornerRadius::same(radius.saturating_add(4))),
    );
    if let Some(&first) = pts.first() {
        pts.push(first);
    }
    painter.extend(Shape::dashed_line(
        &pts,
        Stroke::new(1.5, theme::CURSOR),
        5.0,
        3.0,
    ));
}

/// Height in canvas units of the band a node's title is centred in: the
/// header of a block (expanded or collapsed), or a compact node's box
/// without its swatch strip.
fn title_band(n: &Node) -> f32 {
    if n.has_rows() { HEADER_H } else { NODE_H }
}

/// The inline rename field (#17, #82) over node rectangle `r` (screen
/// space) at zoom `z`, for a title centred in a `band` tall header and a font
/// whose row is `row_h` tall. Returns the field and the `TextEdit` margin,
/// whole pixels as egui rounds margins to them: the text row starts exactly
/// where the title is drawn and is centred on it vertically, so opening the
/// editor doesn't move the name, and the margins scale with zoom.
fn rename_field(r: Rect, band: f32, z: f32, row_h: f32) -> (Rect, Vec2) {
    let title = pos2(r.left() + (STRIPE + PAD) * z, r.top() + band * 0.5 * z);
    let mx = (4.0 * z).round().max(1.0);
    // Inset the field 4 units from the top and bottom of the band.
    let my = (((band - 8.0) * z - row_h) * 0.5).round().max(0.0);
    let half = row_h * 0.5 + my;
    let right = (r.right() - 4.0 * z).max(title.x + mx);
    let field = Rect::from_min_max(
        pos2(title.x - mx, title.y - half),
        pos2(right, title.y + half),
    );
    (field, vec2(mx, my))
}

/// Box size in canvas units; `ch` is the monospace advance at 100%. Blocks
/// grow with their port count and labels.
pub fn node_size(n: &Node, ch: f32) -> Vec2 {
    let chars = |s: &str| s.chars().count() as f32 * ch;
    let w = chars(&n.name) + STRIPE + PAD + title_right(n);
    if n.collapsed {
        return vec2(w.max(MIN_NODE_W).ceil(), HEADER_H);
    }
    let w = w.max(strip_width(n));
    let strip = if n.swatches.is_empty() { 0.0 } else { STRIP_H };
    if !n.has_rows() {
        return vec2(w.max(MIN_NODE_W).ceil(), NODE_H + strip);
    }
    // Names, then every value from one shared column ([`value_col`]).
    let col = value_col(n) * ch;
    let in_w = n
        .inputs
        .iter()
        .map(|p| match port_widget_chars(p) {
            Some(c) => col + c * ch,
            None => match binding_label(p) {
                Some(b) => col + chars(b.trim_start()),
                None => chars(&p.name),
            },
        })
        .fold(0.0, f32::max);
    let out_w = n
        .outputs
        .iter()
        .filter(|_| n.is_block())
        .map(|p| chars(&p.name))
        .fold(0.0, f32::max);
    let ports_w = STRIPE + 2.0 * PAD + in_w + out_w + 3.0 * ch;
    let h = HEADER_H + port_rows(n) as f32 * PORT_ROW + BODY_PAD + strip;
    vec2(w.max(ports_w).max(MIN_NODE_W).ceil(), h)
}

/// The width the swatch strip of `n` needs, padding included (0 without one).
fn strip_width(n: &Node) -> f32 {
    match n.swatches.len() {
        0 => 0.0,
        k => STRIPE + 2.0 * PAD + k as f32 * (STRIP_SWATCH + STRIP_GAP) - STRIP_GAP,
    }
}

/// Where swatch `j` of the strip of `n` sits on its rectangle `r` (canvas
/// units): a row along the bottom of the node, under its ports. `None` for a
/// collapsed node or past the last swatch.
pub fn swatch_rect(n: &Node, r: Rect, j: usize) -> Option<Rect> {
    if n.collapsed || j >= n.swatches.len() {
        return None;
    }
    let bottom = r.bottom() - if n.has_rows() { BODY_PAD } else { 4.0 };
    let x = r.left() + STRIPE + PAD + j as f32 * (STRIP_SWATCH + STRIP_GAP);
    Some(Rect::from_min_max(
        pos2(x, bottom - STRIP_H + 3.0),
        pos2(x + STRIP_SWATCH, bottom - 1.0),
    ))
}

/// The swatch fill for sRGBA bytes (unmultiplied, as a literal writes them).
pub fn rgba_color([r, g, b, a]: [u8; 4]) -> Color32 {
    Color32::from_rgba_unmultiplied(r, g, b, a)
}

/// The widget slot of swatch `j` of `n`: slots `0..inputs` are the inputs'
/// widgets, and the strip's swatches follow them.
pub fn swatch_slot(n: &Node, j: usize) -> usize {
    n.inputs.len() + j
}

/// The literal edited by widget slot `k` of `n` (see [`swatch_slot`]) and its
/// source text.
pub fn slot_lit(n: &Node, k: usize) -> Option<(String, Lit)> {
    match n.inputs.get(k) {
        Some(p) => Some((value_text(p)?.to_string(), widget_lit(p)?)),
        None => {
            let s = n.swatches.get(k - n.inputs.len())?;
            // A per-pixel constructor call has no picker (#98).
            if s.per_pixel {
                return None;
            }
            Some((widgets::text(Lit::Color(s.hex)), Lit::Color(s.hex)))
        }
    }
}

/// One field of a node's widgets: node, widget slot and vector component
/// ([`fields`]).
type Field = (usize, usize, Option<usize>);

/// The fields of widget slot `k` of `n` (#173): one per component of a
/// vector literal (`Some(j)`), else the one widget (`None`).
pub fn fields(n: &Node, k: usize) -> Vec<Option<usize>> {
    match slot_lit(n, k) {
        Some((_, Lit::Vec(c, _))) => (0..c).map(Some).collect(),
        _ => vec![None],
    }
}

/// The text and literal field `part` of widget slot `k` of `n` edits: the
/// whole literal, or a vector's component `j`, a number (#173).
pub fn field_lit(n: &Node, k: usize, part: Option<usize>) -> Option<(String, Lit)> {
    let (t, lit) = slot_lit(n, k)?;
    let Some(j) = part else {
        return Some((t, lit));
    };
    let (r, v) = widgets::components(&t)?.into_iter().nth(j)?;
    Some((t[r].to_string(), Lit::Float(v)))
}

/// The field rectangles of a vector widget at `wr` with `count` components
/// (#173), left to right, `gap` apart.
pub fn component_rects(wr: Rect, count: usize, gap: f32) -> Vec<Rect> {
    let count = count.max(1);
    let w = (wr.width() - gap * (count - 1) as f32) / count as f32;
    (0..count)
        .map(|j| {
            let x = wr.left() + j as f32 * (w + gap);
            Rect::from_min_max(pos2(x, wr.top()), pos2(x + w, wr.bottom()))
        })
        .collect()
}

/// The height of port `k` of `count` on a block's edge, below its top, in
/// canvas units: one row each under the header, or, collapsed (#17),
/// stacked tightly around the header's middle.
fn port_dy(n: &Node, k: usize, count: usize) -> f32 {
    if n.collapsed {
        let step = ((HEADER_H - 10.0) / count.max(1) as f32).min(COLLAPSED_STEP);
        HEADER_H * 0.5 + (k as f32 - (count.max(1) - 1) as f32 * 0.5) * step
    } else {
        HEADER_H + (k as f32 + 0.5) * PORT_ROW
    }
}

/// Where input port `k` of `n` sits on its rectangle `r`, at zoom `z` (1 for
/// canvas units).
pub fn in_port(n: &Node, r: Rect, k: usize, z: f32) -> Pos2 {
    if n.has_rows() {
        pos2(r.left(), r.top() + port_dy(n, k, n.inputs.len()) * z)
    } else {
        pos2(r.left(), r.top() + NODE_H * 0.5 * z)
    }
}

/// Where output port `k` of `n` sits on its rectangle `r`, at zoom `z`.
pub fn out_port(n: &Node, r: Rect, k: usize, z: f32) -> Pos2 {
    if n.has_rows() {
        pos2(r.right(), r.top() + port_dy(n, k, n.outputs.len()) * z)
    } else {
        pos2(r.right(), r.top() + NODE_H * 0.5 * z)
    }
}

/// How far below node `n`'s box (at canvas rect `r`) its thumbnail reaches,
/// when `thumb(n)` says it shows one: room auto-layout leaves (#142).
fn thumb_room(n: &Node, r: Rect, thumb: &dyn Fn(&Node) -> bool) -> f32 {
    if thumb(n) {
        (crate::thumbs::rect_for(n, r, 1.0).bottom() - r.bottom()).max(0.0)
    } else {
        0.0
    }
}

/// What node `n` at canvas rect `r` covers: its box, and its thumbnail when
/// `thumb(n)` says it shows one.
fn footprint(n: &Node, r: Rect, thumb: &dyn Fn(&Node) -> bool) -> Rect {
    if thumb(n) {
        r.union(crate::thumbs::rect_for(n, r, 1.0))
    } else {
        r
    }
}

/// Top-left corners from the layered auto-layout: one column per layer, as
/// wide as its widest node; nodes stack down their column, leaving room
/// under each node that `thumb` says shows a thumbnail (#142), so it never
/// sits under the next node.
pub fn auto_layout(nodes: &[Node], ch: f32, thumb: &dyn Fn(&Node) -> bool) -> Vec<Pos2> {
    let layers = nodes.iter().map(|n| n.layer + 1).max().unwrap_or(0);
    let mut width = vec![0.0f32; layers];
    // How far a layer's nodes' own `uv` nodes (#108) reach left of them:
    // the column leaves room for them.
    let mut lead = vec![0.0f32; layers];
    for n in nodes {
        match &n.instance {
            Some(inst) => {
                let l = nodes.get(inst.owner).map_or(0, |o| o.layer);
                lead[l] = lead[l].max(-inst.offset.x);
            }
            None if n.transient.is_none() => {
                width[n.layer] = width[n.layer].max(node_size(n, ch).x);
            }
            None => {}
        }
    }
    let mut x = vec![0.0f32; layers];
    for l in 1..layers {
        x[l] = x[l - 1] + width[l - 1] + COL_GAP + lead[l];
    }
    let mut y = vec![0.0f32; layers];
    nodes
        .iter()
        .map(|n| {
            let at = pos2(x[n.layer], y[n.layer]);
            // Instances sit by their owners (#94), transient nodes where
            // they were placed (#97): they take no room here.
            if n.instance.is_none() && n.transient.is_none() {
                let size = node_size(n, ch);
                let room = thumb_room(n, Rect::from_min_size(at, size), thumb);
                y[n.layer] += size.y - NODE_H + ROW_PITCH + room;
            }
            at
        })
        .collect()
}

/// Canvas rectangles for `nodes`. Nodes pinned by `#[pos]` go there; nodes
/// with a stored session position keep it; the rest get their auto-layout
/// position (moved down past any node already there), which is then stored
/// so later recompiles keep it too. An implicit value's own node (#94) goes
/// at its offset from its owner. A node that `thumb` says shows a thumbnail
/// takes the room of its box and thumbnail (#142): auto-placed nodes go
/// clear of both.
pub fn layout_with(
    nodes: &[Node],
    pins: &HashMap<NodeKey, Pos2>,
    positions: &mut HashMap<NodeKey, Pos2>,
    ch: f32,
    thumb: &dyn Fn(&Node) -> bool,
) -> Vec<Rect> {
    let auto = auto_layout(nodes, ch, thumb);
    let mut rects: Vec<Option<Rect>> = nodes
        .iter()
        .map(|n| {
            let k = key(n);
            pins.get(&k)
                .or_else(|| positions.get(&k))
                .filter(|_| n.instance.is_none())
                .map(|&p| Rect::from_min_size(p, node_size(n, ch)))
        })
        .collect();
    for (i, n) in nodes.iter().enumerate() {
        if rects[i].is_some() || n.instance.is_some() {
            continue;
        }
        let mut r = Rect::from_min_size(auto[i], node_size(n, ch));
        let taken = |r: Rect, rects: &[Option<Rect>]| {
            let mine = footprint(n, r, thumb);
            rects.iter().zip(nodes).any(|(o, m)| {
                o.is_some_and(|o| footprint(m, o, thumb).expand(8.0).intersects(mine))
            })
        };
        while taken(r, &rects) {
            r = r.translate(vec2(0.0, ROW_PITCH));
        }
        positions.insert(key(n), r.min);
        rects[i] = Some(r);
    }
    let mut rects: Vec<Rect> = rects
        .into_iter()
        .zip(nodes)
        .map(|(r, n)| r.unwrap_or(Rect::from_min_size(Pos2::ZERO, node_size(n, ch))))
        .collect();
    crate::instances::follow(nodes, &mut rects);
    rects
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    /// Output port `.1` of node `.0`.
    Output(usize, usize),
    /// Input port `.1` of node `.0`.
    Input(usize, usize),
    Body(usize),
}

impl Hit {
    pub fn node(self) -> usize {
        match self {
            Hit::Output(i, _) | Hit::Input(i, _) | Hit::Body(i) => i,
        }
    }
}

/// What is under canvas point `p`. Ports (within `slop` canvas units of their
/// centre) win over bodies; later nodes are drawn on top, so they win too.
pub fn hit(nodes: &[Node], rects: &[Rect], p: Pos2, slop: f32) -> Option<Hit> {
    let ports = nodes.iter().zip(rects).enumerate().rev();
    for (i, (n, &r)) in ports {
        for k in 0..n.outputs.len() {
            if out_port(n, r, k, 1.0).distance(p) <= slop {
                return Some(Hit::Output(i, k));
            }
        }
        for k in 0..n.inputs.len() {
            if in_port(n, r, k, 1.0).distance(p) <= slop {
                return Some(Hit::Input(i, k));
            }
        }
    }
    rects.iter().rposition(|r| r.contains(p)).map(Hit::Body)
}

/// Where node `n` at canvas rect `r` can be grabbed besides its box (#175):
/// the column under it that holds its subtitle (`sub`, its laid-out screen
/// size at zoom `z`, when drawn) and its thumbnail (when `thumb`), gaps
/// included. `None` when it shows neither.
pub fn grip(n: &Node, r: Rect, z: f32, sub: Option<Vec2>, thumb: bool) -> Option<Rect> {
    let sub = sub.map(|s| {
        let top = r.center_bottom() + vec2(0.0, (4.0 * z).max(SUBTITLE_MIN_GAP) / z);
        Rect::from_min_size(pos2(top.x - s.x / z * 0.5, top.y), s / z)
    });
    let thumb = thumb.then(|| crate::thumbs::rect_for(n, r, 1.0));
    let g = match (sub, thumb) {
        (Some(a), Some(b)) => a.union(b),
        (a, b) => a.or(b)?,
    };
    Some(g.with_min_y(r.bottom()))
}

/// What a press at canvas point `p` grabs: as [`hit`], except that where no
/// box or port is, a node's [`grip`] (`grip(i, rects[i])`) counts as its body
/// (#175), so its thumbnail and subtitle move it like its box. Boxes win
/// over grips; later nodes win among grips.
pub fn grab_hit(
    nodes: &[Node],
    rects: &[Rect],
    p: Pos2,
    slop: f32,
    grip: &dyn Fn(usize, Rect) -> Option<Rect>,
) -> Option<Hit> {
    hit(nodes, rects, p, slop).or_else(|| {
        (0..nodes.len().min(rects.len()))
            .rev()
            .find(|&i| grip(i, rects[i]).is_some_and(|g| g.contains(p)))
            .map(Hit::Body)
    })
}

/// What a dragged wire would be dropped on at `p`: as [`hit`], except that a
/// node's input row counts as its input port ([`input_row`], #141); the
/// header (and a compact node's body) is still the body, for the M5 rules.
pub fn drop_hit(nodes: &[Node], rects: &[Rect], p: Pos2, slop: f32) -> Option<Hit> {
    match hit(nodes, rects, p, slop) {
        Some(Hit::Body(i)) => {
            Some(input_row(&nodes[i], rects[i], p).map_or(Hit::Body(i), |k| Hit::Input(i, k)))
        }
        h => h,
    }
}

/// The output a wire pulled from an input would be dropped on at `h`: an
/// output port, or the body of a node with exactly one output.
pub fn output_of(nodes: &[Node], h: Hit) -> Option<(usize, usize)> {
    match h {
        Hit::Output(i, k) => Some((i, k)),
        Hit::Body(i) if nodes[i].outputs.len() == 1 => Some((i, 0)),
        _ => None,
    }
}

/// Ask `check(node, output)` about every output port in `nodes`, for a wire
/// pulled from an input.
pub fn sources(
    nodes: &[Node],
    check: &mut dyn FnMut(usize, usize) -> Result<(), String>,
) -> Targets {
    let mut t = Targets::new();
    for (i, n) in nodes.iter().enumerate() {
        for k in 0..n.outputs.len() {
            t.insert((i, k), check(i, k));
        }
    }
    t
}

/// Whether each block input port may take a wire from a source, by
/// `(node, input)`: `Ok`, or why not.
pub type Targets = HashMap<(usize, usize), Result<(), String>>;

/// Ask `check(node, input)` about every input row in `nodes` (block, call
/// and expression nodes).
pub fn targets(
    nodes: &[Node],
    check: &mut dyn FnMut(usize, usize) -> Result<(), String>,
) -> Targets {
    let mut t = Targets::new();
    for (i, n) in nodes.iter().enumerate().filter(|(_, n)| n.has_rows()) {
        for k in 0..n.inputs.len() {
            t.insert((i, k), check(i, k));
        }
    }
    t
}

/// The rectangle around every node (and the subtitles under them).
pub fn bounds(rects: &[Rect]) -> Option<Rect> {
    let mut it = rects.iter().filter(|r| r.is_positive());
    let first = *it.next()?;
    let b = it.fold(first, |a, r| a.union(*r));
    Some(b.with_max_y(b.max.y + 18.0))
}

/// Whether node `n` can show a thumbnail, so its menu offers one (#86): a
/// block, a call or expression `let` (#85), an out, or a vector or colour
/// param; not an error node.
pub fn can_preview(n: &Node) -> bool {
    if n.broken.is_some() {
        return false;
    }
    match n.kind {
        Some(StmtKind::Block | StmtKind::Let | StmtKind::Pass | StmtKind::Out) => true,
        Some(StmtKind::Param) => n
            .outputs
            .first()
            .and_then(|p| p.ty)
            .is_some_and(crate::thumbs::param_shows),
        _ => false,
    }
}

/// Where a node's subtitle hangs (its top centre) under the node's screen
/// rect `r` at zoom `z`: clear of the code cursor's ring (#163).
pub fn subtitle_anchor(r: Rect, z: f32) -> Pos2 {
    r.center_bottom() + vec2(0.0, (4.0 * z).max(SUBTITLE_MIN_GAP))
}

/// The screen rect of subtitle `s` under node rect `r` at zoom `z`, as the
/// canvas draws it, or `None` when it is not drawn (empty, or zoomed out
/// past half size): what an agent's mark outlines with the node (#142).
pub fn subtitle_rect(ui: &Ui, r: Rect, z: f32, s: &str) -> Option<Rect> {
    if z < 0.5 || s.is_empty() {
        return None;
    }
    let font = FontId::new((theme::FONT_SIZE - 2.0) * z, FontFamily::Monospace);
    let g = ui.painter().layout_no_wrap(s.to_string(), font, DIM);
    let top = subtitle_anchor(r, z);
    Some(Rect::from_min_size(
        pos2(top.x - g.size().x / 2.0, top.y),
        g.size(),
    ))
}

/// What fitting the view frames: every node rectangle, plus the thumbnail
/// under each node that `previewed` says shows one (canvas units).
pub fn fit_rects(nodes: &[Node], rects: &[Rect], previewed: impl Fn(&Node) -> bool) -> Vec<Rect> {
    let thumbs = nodes
        .iter()
        .zip(rects)
        .filter(|&(n, r)| r.is_positive() && previewed(n))
        .map(|(n, &r)| crate::thumbs::rect_for(n, r, 1.0));
    rects.iter().copied().chain(thumbs).collect()
}

/// Grid pitch (canvas units) and dot opacity at `zoom`: the pitch doubles
/// whenever the dots would be closer than 12 px, and the dots fade out as the
/// view zooms out.
pub fn grid_step(zoom: f32) -> (f32, f32) {
    let mut step = GRID;
    while step * zoom < 12.0 {
        step *= 2.0;
    }
    (step, zoom.clamp(0.3, 1.0))
}

/// The hover text for a port: its name and type, and what feeds an input.
/// What a read-only expression chip's tip says it takes (#173).
const CHIP_HINT: &str = "an expression: right-click › edit in code";

pub fn port_tip(g: &Graph, h: Hit) -> Option<String> {
    let ty = |p: &Port| p.ty.map_or("?", |t| t.name());
    match h {
        Hit::Output(i, k) => {
            let n = &g.nodes[i];
            let p = n.outputs.get(k)?;
            Some(if n.is_block() {
                format!("{}.{}: {}", n.name, p.name, ty(p))
            } else {
                format!("{}: {}", n.name, ty(p))
            })
        }
        Hit::Input(i, k) => {
            let n = &g.nodes[i];
            let p = n.inputs.get(k)?;
            let from: Vec<String> = g
                .edges
                .iter()
                .filter(|e| e.to == i && e.input == k)
                .map(|e| source_label(&g.nodes, e))
                .collect();
            let name = if n.has_rows() { p.name.as_str() } else { "in" };
            Some(match &p.binding {
                // A constant expression shows its value too (#177).
                Binding::Expr(t) => match widgets::constant(t) {
                    Some(v) => format!("{name}: {} = {t} = {}", ty(p), constant_text(v)),
                    None => format!("{name}: {} = {t}", ty(p)),
                },
                Binding::Default(t) => format!("{name}: {} = {t} (default)", ty(p)),
                // Read-only on the node (#173): edited in code.
                Binding::Chip(t) if from.is_empty() => {
                    format!(
                        "{name}: {} = {t}
{CHIP_HINT}",
                        ty(p)
                    )
                }
                Binding::Chip(t) => format!(
                    "{name}: {} = {t} ← {}
{CHIP_HINT}",
                    ty(p),
                    from.join(", ")
                ),
                Binding::Placeholder(t) => format!(
                    "{name}: {} · not connected: wire a {} in (stand-in: {t})",
                    ty(p),
                    placeholder_hint(p)
                ),
                Binding::None if n.is_block() => format!("{name}: {} · not connected", ty(p)),
                Binding::None if n.has_rows() => format!("{name}: {} · required", ty(p)),
                _ if p.ty.is_none() => format!("{name} ← {}", from.join(", ")),
                _ => format!("{name}: {} ← {}", ty(p), from.join(", ")),
            })
        }
        Hit::Body(_) => None,
    }
}

enum Drag {
    Pan,
    /// Move these nodes by `delta` (canvas units) so far.
    Move {
        keys: Vec<NodeKey>,
        delta: Vec2,
    },
    /// A wire from output port `.1` of node `.0`, and where it may go.
    Connect(usize, usize, Targets),
    /// The wire into input `input` of block `node`, pulled off its port;
    /// `from` is its source port, and `targets` the inputs it may move to.
    Detach {
        node: usize,
        input: usize,
        from: (usize, usize),
        targets: Targets,
    },
    /// A new wire pulled out of input `input` of node `node`, to be dropped
    /// on an output; `outputs` says which outputs may feed it, by
    /// `(node, output)`.
    ConnectIn {
        node: usize,
        input: usize,
        outputs: Targets,
    },
    /// Box select, corners in canvas units.
    Select {
        from: Pos2,
        to: Pos2,
        mode: SelectMode,
    },
}

/// What a box selection does with the nodes it touches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectMode {
    /// A plain drag: they become the selection.
    Replace,
    /// Shift+drag: they are added to it.
    Add,
    /// Ctrl+drag: they are removed from it.
    Remove,
}

impl SelectMode {
    /// The mode for the modifiers held when the drag started.
    pub fn of(shift: bool, ctrl: bool) -> SelectMode {
        if shift {
            SelectMode::Add
        } else if ctrl {
            SelectMode::Remove
        } else {
            SelectMode::Replace
        }
    }
}

/// `selection` after a box selection in `mode` touching `touched`.
pub fn box_select<K: Clone + Eq + std::hash::Hash>(
    selection: &mut HashSet<K>,
    touched: impl IntoIterator<Item = K>,
    mode: SelectMode,
) {
    if mode == SelectMode::Replace {
        selection.clear();
    }
    for k in touched {
        if mode == SelectMode::Remove {
            selection.remove(&k);
        } else {
            selection.insert(k);
        }
    }
}

/// A press on a number widget, or on a vector's component field (#86,
/// #173): released in place it is a click, which types; moved past
/// [`widgets::CLICK_SLOP`] it scrubs.
struct LitPress {
    key: NodeKey,
    input: usize,
    /// The vector component pressed ([`fields`]), `None` for a number.
    part: Option<usize>,
    /// The literal when the press started; drag steps are scaled to it.
    start: Lit,
    press: widgets::Press,
}

/// The inline name editor of a node being renamed (#17).
/// How an inline text field on the canvas ends this frame (#168).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FieldEnd {
    /// Still being typed into.
    Open,
    /// Enter, or the field lost the keyboard (a click on the canvas,
    /// another node or another pane): keep the text.
    Commit,
    /// Esc: drop the text, changing nothing.
    Cancel,
}

/// [`FieldEnd`] for the field `resp` this frame.
pub(crate) fn field_end(ui: &Ui, resp: &egui::Response) -> FieldEnd {
    let (enter, esc) = ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape)));
    if esc {
        FieldEnd::Cancel
    } else if enter || !resp.has_focus() {
        FieldEnd::Commit
    } else {
        FieldEnd::Open
    }
}

struct Renaming {
    key: NodeKey,
    buf: String,
    /// Focus the field on the next frame.
    fresh: bool,
}

/// A path row being typed into (#99): after a click on its file name.
struct PathType {
    key: NodeKey,
    input: usize,
    buf: String,
    fresh: bool,
}

/// A widget being typed into (#86): after a click, or reached with Tab.
struct LitType {
    key: NodeKey,
    input: usize,
    /// The vector component typed into ([`fields`]), `None` for a whole
    /// widget.
    part: Option<usize>,
    buf: String,
    like: Lit,
    /// Focus the field, its text selected, on the next frame.
    fresh: bool,
}

/// The dropdown open on an enum argument (#85).
struct Choosing {
    key: NodeKey,
    input: usize,
    /// Opened this frame: the opening click is not a click elsewhere.
    fresh: bool,
}

/// The colour picker open on a swatch.
struct Picker {
    key: NodeKey,
    input: usize,
    /// Opened this frame: the opening click is not a click elsewhere.
    fresh: bool,
}

/// A node attribute edited from the node menu (#40).
enum AttrEdit {
    /// "set colour…": a picker under the node, showing `rgba`.
    Color {
        key: NodeKey,
        rgba: [u8; 4],
        /// Opened this frame: the opening click is not a click elsewhere.
        fresh: bool,
    },
    /// "edit doc": a one-line editor under the node.
    Doc {
        key: NodeKey,
        buf: String,
        /// Focus the field on the next frame.
        fresh: bool,
    },
    /// An `out`'s export size (#215), from its size readout or its menu:
    /// presets and a field under the node.
    Size {
        key: NodeKey,
        buf: String,
        fresh: bool,
    },
}

/// The size presets on an `out` node (#215): the square sizes; `auto` is
/// the bake size, and anything else is typed.
pub const SIZE_PRESETS: [u32; 5] = [256, 512, 1024, 2048, 4096];

/// A size as its field shows it: `512`, or `2048x1024`.
fn size_field((w, h): (u32, u32)) -> String {
    if w == h {
        w.to_string()
    } else {
        format!("{w}x{h}")
    }
}

/// One of an `out` node's header controls (#152, #215).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutControl {
    Eye,
    Size,
}

/// The `out` header control at screen point `p`, on the topmost node there.
pub fn out_control_at(
    nodes: &[Node],
    rects: &[Rect],
    view: View,
    origin: Pos2,
    p: Pos2,
) -> Option<(usize, OutControl)> {
    let z = view.zoom;
    if z * theme::FONT_SIZE < 4.0 {
        return None;
    }
    for (i, (n, &r)) in nodes.iter().zip(rects).enumerate().rev() {
        let r = view.rect_to_screen(origin, r);
        if let Some(e) = eye_rect(n, r, z)
            && e.expand(2.0 * z).contains(p)
        {
            return Some((i, OutControl::Eye));
        }
        if size_rect(n, r, z).is_some_and(|s| s.contains(p)) {
            return Some((i, OutControl::Size));
        }
        if r.contains(p) {
            return None;
        }
    }
    None
}

/// The tint a node gets when "set colour…" opens on a node without one.
const DEFAULT_TINT: [u8; 4] = [0x5f, 0x87, 0xaf, 0xff];

/// A node attribute to write (#40).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttrChange {
    /// `#[color(hex)]` on statement `stmt`, or no colour.
    Color { stmt: usize, hex: Option<String> },
    /// `#[doc("text")]` on statement `stmt`; a blank text removes it.
    Doc { stmt: usize, text: String },
}

/// A literal widget changed: input `input` of block node `node` is now
/// `text`.
#[derive(Clone, Debug, PartialEq)]
pub struct LitChange {
    pub node: usize,
    pub input: usize,
    pub text: String,
}

/// A node chosen in the add-node palette (#13).
#[derive(Clone, Debug)]
pub struct AddNode {
    pub entry: palette::Entry,
    /// Where it goes: canvas units, snapped to the grid.
    pub at: (i64, i64),
    /// The output port it is wired from: `(node, output)`.
    pub from: Option<(usize, usize)>,
    /// A quick expression typed into the palette (#87): when set, it is
    /// inserted instead of `entry`.
    pub expr: Option<String>,
    /// Wired from a `uv` / `texel` node (#169): the value's name and that
    /// node's corner (canvas units), so the new node shares it.
    pub share: Option<(String, (i64, i64))>,
}

/// A node operation from the context menu or a key, by statement index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeOp {
    /// Wrap a plain `let` in a block (#16).
    Promote(usize),
    /// Replace a single-expression block by a plain `let` (#16).
    Inline(usize),
    /// Turn a `let` into a `pass` item (#79, docs/guides/passes.md).
    Materialise(usize),
    /// Turn a `pass` item back into a plain `let` (#79).
    MakePlain(usize),
    /// Rename an item and every reference to it (#17).
    Rename { stmt: usize, to: String },
    /// Duplicate items; each with its node's top-left corner (snapped), for
    /// one without a `#[pos]` (#17).
    Duplicate(Vec<(usize, (i64, i64))>),
    /// Delete items, resetting what they were wired to (#17).
    Delete(Vec<usize>),
    /// Turn `#[collapsed]` on or off (#17).
    Collapse { stmt: usize, on: bool },
    /// Export an `out`, or make it preview-only (`#[export(false)]`, #152).
    Export { stmt: usize, on: bool },
    /// An `out`'s own size (`#[size]`, #215); `None` is the bake size.
    Size {
        stmt: usize,
        size: Option<(u32, u32)>,
    },
    /// Copy items to the clipboard as isoline text, each with its node's
    /// top-left corner (snapped) for one without a `#[pos]` (#105).
    Copy(Vec<(usize, (i64, i64))>),
    /// Copy, then delete in one edit: the items by the #17 rules, selected
    /// `uv` / `texel` nodes by #108's ([`crate::instances::target`]s).
    Cut {
        items: Vec<(usize, (i64, i64))>,
        implicit: Vec<(usize, String)>,
    },
    /// Paste clipboard text with the group's top-left corner at `at`
    /// (canvas units, snapped) (#105).
    Paste { text: String, at: (i64, i64) },
}

/// What the user asked for this frame.
#[derive(Default)]
pub struct Output {
    /// A literal widget edit (#12), as a span rewrite of the binding.
    pub literal: Option<LitChange>,
    /// Select this statement (jump the code cursor to it).
    pub select: Option<usize>,
    /// "edit in code" on a read-only expression chip (#173): put the code
    /// cursor on expression `.1` of statement `.0`.
    pub edit_code: Option<(usize, String)>,
    pub wire: Option<Wire>,
    /// A wire dropped where it cannot be connected, and why.
    pub refused: Option<String>,
    /// Nodes moved to new grid-snapped positions, to write as `#[pos(x, y)]`
    /// in one edit.
    pub place: Vec<(NodeKey, i64, i64)>,
    /// Edits of implicit-value instances (#94): moved `uv` nodes; with
    /// `place`, one edit.
    pub instances: Vec<crate::instances::Change>,
    /// Deleted `uv` / `texel` nodes (#108), as [`crate::instances::target`]s:
    /// their references are disconnected and their attributes removed, as
    /// one edit.
    pub delete_implicit: Vec<(usize, String)>,
    /// With `wire`: save the wired implicit node as the consumer's own
    /// instance (#97), in the same edit; a transient node goes once it is.
    pub adopt: Option<Adopt>,
    /// The transient nodes changed (#97): the app puts
    /// [`Canvas::transients`] into the graph.
    pub transients: bool,
    /// Set `#[preview]` on this block statement: off, or showing an output
    /// (#14, #33).
    pub preview: Option<(usize, crate::placement::PreviewAttr)>,
    /// Show or hide every thumbnail (#86).
    pub toggle_previews: bool,
    /// Insert a node from the add-node palette (#13).
    pub add: Option<AddNode>,
    /// A node operation (#16, #17).
    pub op: Option<NodeOp>,
    /// Set a node's colour or doc (#40).
    pub attr: Option<AttrChange>,
    /// Open the code editor on this node (#15).
    pub expand: Option<(usize, Expand)>,
    /// Each node's box on screen, by graph index.
    pub screen: Vec<Rect>,
    /// The node or port under the pointer (#104: `session state`).
    pub hover: Option<Hit>,
    /// Browse for a path row's file (#99): (node, input).
    pub path_pick: Option<(usize, usize)>,
    /// Write a path row's path relative or absolute (#99): (node, input).
    pub path_convert: Option<(usize, usize, isoline_lang::paths::Mode)>,
    /// Files dropped from the OS (#99).
    pub drop_files: Option<DropFiles>,
}

/// Files dropped on the canvas (#99): onto a path row, or where they fell.
#[derive(Clone, Debug)]
pub struct DropFiles {
    pub files: Vec<std::path::PathBuf>,
    /// Canvas units.
    pub at: (f32, f32),
    /// The path row under the drop: (node, input).
    pub onto: Option<(usize, usize)>,
}

/// The [`Adopt`] for a wire from node `from` into node `to` (`rects` in
/// canvas units): when `from` is a transient node (#97), it becomes `to`'s
/// own instance where it stands; when it is another reader's `uv` node,
/// `to` shares it (#169): its own lands exactly on it.
pub fn adopt(nodes: &[Node], rects: &[Rect], from: usize, to: usize) -> Option<Adopt> {
    let n = nodes.get(from)?;
    let owner = nodes.get(to)?.stmt?;
    let (at, corner) = (rects.get(from)?.min, rects.get(to)?.min);
    let (transient, at) = match (n.transient, &n.instance) {
        (Some(id), _) => (Some(id), crate::instances::offset(at, corner)),
        (None, Some(inst)) if inst.owner != to => (None, crate::instances::offset_to(at, corner)),
        _ => return None,
    };
    Some(Adopt {
        transient,
        change: crate::instances::Change::Set {
            owner,
            name: n.name.clone(),
            at,
        },
    })
}

/// A wire from an implicit value saved as its consumer's own instance (#97).
#[derive(Clone, Debug, PartialEq)]
pub struct Adopt {
    /// The transient node wired, dropped once the edit is made; `None` for a
    /// fresh node from the palette opened on an input.
    pub transient: Option<u32>,
    pub change: crate::instances::Change,
}

/// Which code a node editor opens on (#15).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expand {
    /// Double-click or Enter: a block's body, or a plain `let`, `param` or
    /// `out`'s whole statement.
    Code,
    /// "edit": the whole statement; for a block, its header and body (#47).
    Whole,
}

/// Canvas state kept for the session: the view and every node's position.
pub struct Canvas {
    pub view: View,
    /// Session positions: auto-layout results and nodes without a statement.
    positions: HashMap<NodeKey, Pos2>,
    /// `#[pos]` positions from the last text that parsed or recovered.
    pins: HashMap<NodeKey, Pos2>,
    parse_ok: bool,
    selection: HashSet<NodeKey>,
    /// Whether Shift, Ctrl and Alt were held at the last primary press.
    press_shift: bool,
    press_ctrl: bool,
    press_alt: bool,
    drag: Option<Drag>,
    /// The node the context menu was opened on.
    menu: Option<usize>,
    /// The connected input the context menu was opened on (#56).
    menu_input: Option<(usize, usize)>,
    /// The wire the context menu was opened on (#56).
    menu_wire: Option<WireKey>,
    /// The selected wire: Del or Backspace removes it (#56).
    wire_sel: Option<WireKey>,
    /// The context menu was open last frame: no hover tips over it.
    menu_open: bool,
    /// The colour picker or doc editor opened from the node menu (#40).
    attr_edit: Option<AttrEdit>,
    /// Where the context menu was opened (canvas units), for the nodes its
    /// empty-canvas entries add (#47).
    menu_at: Pos2,
    /// Where a paste asked for from the menu goes (#105): the clipboard's
    /// text arrives as a paste event on a later frame.
    paste_at: Option<Pos2>,
    fit: bool,
    lit_press: Option<LitPress>,
    lit_type: Option<LitType>,
    path_type: Option<PathType>,
    /// The graph's folder (#99), for which path conversions apply; `None`
    /// for an unsaved graph. Set by the app.
    pub graph_dir: Option<String>,
    picker: Option<Picker>,
    /// The dropdown of an enum argument, when open (#85).
    choosing: Option<Choosing>,
    /// The add-node palette, when open.
    palette: Option<palette::State>,
    /// The palette's entries.
    items: Vec<palette::Item>,
    /// The text of the last sync that parsed, for the palette's live check
    /// of a quick expression (#87).
    text: String,
    /// The output port showing a `+`: it was hovered, and the pointer has
    /// not left the port or the `+` since.
    plus: Option<(NodeKey, usize)>,
    /// The input port showing a `+` (#97): a vec2 input, hovered, not wired.
    plus_in: Option<(NodeKey, usize)>,
    /// The transient `uv` / `texel` nodes (#97), as `(id, name)`: placed from
    /// the palette, not in the text until wired. The app adds them to the
    /// graph after every build ([`crate::graph::Graph::set_transients`]).
    transients: Vec<(u32, String)>,
    next_transient: u32,
    /// The node whose name is being edited (#17).
    renaming: Option<Renaming>,
    /// Whether node keys (F2, Ctrl+D, Del) may act this frame: the app is in
    /// NORMAL mode with no overlay open.
    pub keys: bool,
    /// The colours of the file's literals, offered in the colour picker (#50).
    pub colours: Vec<[u8; 4]>,
    /// Frame these nodes on the next draw (a caller's `session focus` /
    /// `frame`, #104).
    frame_keys: Option<Vec<NodeKey>>,
}

impl Default for Canvas {
    fn default() -> Canvas {
        Canvas {
            view: View::default(),
            positions: HashMap::new(),
            pins: HashMap::new(),
            parse_ok: true,
            selection: HashSet::new(),
            press_shift: false,
            press_ctrl: false,
            press_alt: false,
            drag: None,
            menu: None,
            menu_input: None,
            menu_wire: None,
            wire_sel: None,
            menu_open: false,
            attr_edit: None,
            menu_at: Pos2::ZERO,
            paste_at: None,
            fit: true,
            lit_press: None,
            lit_type: None,
            path_type: None,
            graph_dir: None,
            picker: None,
            choosing: None,
            palette: None,
            items: palette::items(),
            text: String::new(),
            plus: None,
            plus_in: None,
            transients: Vec::new(),
            next_transient: 0,
            renaming: None,
            keys: false,
            colours: Vec::new(),
            frame_keys: None,
        }
    }
}

impl Canvas {
    /// Fit every node in view on the next frame.
    pub fn request_fit(&mut self) {
        self.fit = true;
    }

    /// Frame the nodes `keys` on the next draw (#104); none: every node.
    pub fn request_frame(&mut self, keys: Vec<NodeKey>) {
        if keys.is_empty() {
            self.fit = true;
        } else {
            self.frame_keys = Some(keys);
        }
    }

    /// The selected nodes, in no particular order.
    pub fn selected(&self) -> impl Iterator<Item = &NodeKey> {
        self.selection.iter()
    }

    /// The selected wire, as (from, output, to, input) names (#56).
    pub fn selected_wire(&self) -> Option<&WireKey> {
        self.wire_sel.as_ref()
    }

    /// Forget positions (another file was opened). Transient nodes go too.
    pub fn reset(&mut self) {
        *self = Canvas::default();
    }

    /// The transient `uv` / `texel` nodes (#97), as `(id, name)`.
    pub fn transients(&self) -> &[(u32, String)] {
        &self.transients
    }

    /// Place a new transient `name` node (`uv` or `texel`) with its corner
    /// at canvas point `at` (#97), selected. The graph gets it once the app
    /// calls [`crate::graph::Graph::set_transients`].
    pub fn add_transient(&mut self, name: &str, at: Pos2) -> u32 {
        let id = self.next_transient;
        self.next_transient += 1;
        self.transients.push((id, name.to_string()));
        let k = transient_key(name, id);
        self.positions.insert(k.clone(), at);
        self.selection.clear();
        self.selection.insert(k);
        id
    }

    /// Drop transient node `id`: deleted, or saved as an instance once wired.
    pub fn remove_transient(&mut self, id: u32) {
        if let Some(j) = self.transients.iter().position(|(t, _)| *t == id) {
            let (_, name) = self.transients.remove(j);
            let k = transient_key(&name, id);
            self.positions.remove(&k);
            self.selection.remove(&k);
        }
    }

    /// Read node positions from a fresh compile of `text`, also after a parse
    /// error the parser recovered from (#49). Otherwise the last good
    /// positions are kept.
    pub fn sync(&mut self, text: &str, compiled: &Compiled) {
        self.parse_ok = crate::graph::parses(text, compiled) || crate::graph::recovered(compiled);
        if self.parse_ok {
            self.pins = pins(&compiled.file);
            // The palette lists the file's `fn`s (#68).
            self.items = palette::items_for(&compiled.file, text);
            if self.text != text {
                self.text = text.to_string();
                // The live check was against the old text.
                if let Some(st) = self.palette.as_mut() {
                    st.quick = None;
                }
            }
        }
    }

    /// Whether a canvas text field (a widget being typed into) wants the
    /// keyboard, so NORMAL-mode keys must not see it.
    pub fn wants_keys(&self) -> bool {
        self.lit_type.is_some()
            || self.path_type.is_some()
            || self.palette.is_some()
            || self.renaming.is_some()
            || matches!(self.attr_edit, Some(AttrEdit::Doc { .. }))
    }

    /// The selected node, when exactly one is selected.
    pub fn single_pick(&self) -> Option<&NodeKey> {
        let mut it = self.selection.iter();
        let one = it.next();
        if it.next().is_some() { None } else { one }
    }

    /// Whether the last synced text parsed, or the parser recovered from its
    /// parse error (#49), so the graph matches it and `#[pos]` edits are safe.
    pub fn parse_ok(&self) -> bool {
        self.parse_ok
    }

    /// Draw `graph` in `rect` and handle mouse input. `subtitles[i]` is shown
    /// under node `i`; `selected` is the statement under the code cursor.
    /// `check(from, out, to, input)` says whether output `out` of node `from`
    /// may be wired into input `input` of block `to`; it is asked once per
    /// port when a wire drag starts. `tip(i)` is node `i`'s help tooltip
    /// (#40), asked only while the pointer rests on it.
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut Ui,
        rect: Rect,
        graph: &Graph,
        subtitles: &[String],
        selected: Option<usize>,
        check: &mut dyn FnMut(usize, usize, usize, usize) -> Result<(), String>,
        tip: &dyn Fn(usize) -> Option<String>,
    ) -> Output {
        let nodes = graph.nodes.as_slice();
        let mut out = Output::default();
        let ch = theme::char_width(ui);
        let origin = rect.min;
        let ctx = ui.ctx().clone();
        let base = layout_with(nodes, &self.pins, &mut self.positions, ch, &|n| {
            crate::thumbs::is_previewed(&ctx, n)
        });
        let mut rects = base.clone();
        // `uv` nodes on one spot are one node (#169): selecting one selects
        // its group, so it moves, deletes and highlights as one.
        let first = crate::instances::shared(nodes, &base);
        self.join_shared(nodes, &first);
        if self.fit && rect.is_positive() {
            let ctx = ui.ctx().clone();
            let framed = fit_rects(nodes, &rects, |n| crate::thumbs::is_previewed(&ctx, n));
            if let Some(b) = bounds(&framed) {
                self.view = View::fit(b, rect, FIT_MARGIN);
            }
            self.fit = false;
        }
        if let Some(keys) = self.frame_keys.take()
            && rect.is_positive()
        {
            let picked: Vec<Rect> = nodes
                .iter()
                .zip(&rects)
                .filter(|(n, _)| keys.contains(&key(n)))
                .map(|(_, r)| *r)
                .collect();
            if let Some(b) = bounds(&picked) {
                self.view = View::fit(b, rect, FIT_MARGIN);
            }
        }

        let resp = ui.interact(rect, Id::unique("isoline-canvas"), Sense::click_and_drag());
        let pointer = ui.ctx().pointer_latest_pos();
        let port_font_1 = FontId::new(theme::FONT_SIZE - 1.0, FontFamily::Monospace);
        let pch = ui.ctx().fonts_mut(|f| f.glyph_width(&port_font_1, 'M'));
        // What each node shows under its box, as drawn below: its subtitle's
        // screen size and whether it has a thumbnail, so a press there grabs
        // the node (#175).
        let grip_z = self.view.zoom;
        let grip_font = FontId::new((theme::FONT_SIZE - 2.0) * grip_z, FontFamily::Monospace);
        let grip_parts: Vec<(Option<Vec2>, bool)> = nodes
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let sub = subtitles
                    .get(i)
                    .filter(|s| grip_z >= 0.5 && !s.is_empty())
                    .map(|s| {
                        ui.painter()
                            .layout_no_wrap(s.clone(), grip_font.clone(), DIM)
                            .size()
                    });
                (sub, crate::thumbs::is_previewed(&ctx, n))
            })
            .collect();
        let grip_of = |i: usize, r: Rect| {
            let (sub, thumb) = grip_parts.get(i).copied()?;
            grip(&nodes[i], r, grip_z, sub, thumb)
        };
        let hit_at = |view: &View, s: Pos2, rects: &[Rect]| {
            grab_hit(
                nodes,
                rects,
                view.to_canvas(origin, s),
                PORT_R + 5.0 / view.zoom,
                &grip_of,
            )
        };
        let drop_at = |view: &View, s: Pos2, rects: &[Rect]| {
            drop_hit(
                nodes,
                rects,
                view.to_canvas(origin, s),
                PORT_R + 5.0 / view.zoom,
            )
        };

        // Zoom around the cursor: wheel or pinch.
        if resp.hovered()
            && let Some(p) = pointer
        {
            let (scroll, pinch) = ui.input(|i| (i.smooth_scroll_delta.y, i.zoom_delta()));
            let factor = pinch * (scroll * 0.002).exp();
            if (factor - 1.0).abs() > 1e-4 {
                self.view.zoom_around(origin, p, factor);
            }
        }

        // Drags: the right or middle button pans, empty space draws a
        // selection box (Shift adds, Ctrl removes), a body moves its node (or
        // the whole selection when it is selected), an output port starts a
        // connection. A right click without a drag opens the context menu.
        // Modifiers as they were when the primary button went down: a quick
        // click can press and release Shift before the frame that sees the
        // click runs.
        let press_mods = ui.input(|i| {
            i.events.iter().rev().find_map(|e| match e {
                egui::Event::PointerButton {
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers,
                    ..
                } => Some(*modifiers),
                _ => None,
            })
        });
        if let Some(m) = press_mods {
            self.press_shift = m.shift;
            self.press_ctrl = m.command;
            self.press_alt = m.alt;
        }
        let shift = self.press_shift || ui.input(|i| i.modifiers.shift);
        // Alt held: a click on a wire disconnects it (#206).
        let alt_now = ui.input(|i| i.modifiers.alt);
        let alt = self.press_alt || alt_now;
        if resp.drag_started() {
            let press = ui.input(|i| i.pointer.press_origin()).or(pointer);
            let under = press.and_then(|p| hit_at(&self.view, p, &rects));
            self.drag = if resp.dragged_by(PointerButton::Middle)
                || resp.dragged_by(PointerButton::Secondary)
            {
                Some(Drag::Pan)
            } else if resp.dragged_by(PointerButton::Primary) {
                // The source of the wire into input `k` of node `i`: a block
                // input's, or a plain node's first (its source input's, #56).
                let wire_in = |i: usize, k: usize| {
                    let n = &nodes[i];
                    let wired = n.inputs.get(k).is_some_and(|p| p.binding == Binding::Wire);
                    graph
                        .edges
                        .iter()
                        .find(|e| wired && e.to == i && e.input == k)
                        .map(|e| (e.from, e.out))
                };
                Some(match under {
                    Some(Hit::Output(i, k)) => {
                        Drag::Connect(i, k, targets(nodes, &mut |t, input| check(i, k, t, input)))
                    }
                    Some(Hit::Input(i, k)) => match wire_in(i, k) {
                        Some((f, o)) => Drag::Detach {
                            node: i,
                            input: k,
                            from: (f, o),
                            // A plain node's wire can only be unplugged, or
                            // replaced by dropping it on an output.
                            targets: if nodes[i].has_rows() {
                                targets(nodes, &mut |t, input| {
                                    if (t, input) == (i, k) {
                                        Err("the wire is already here".into())
                                    } else {
                                        check(f, o, t, input)
                                    }
                                })
                            } else {
                                Targets::new()
                            },
                        },
                        None => Drag::ConnectIn {
                            node: i,
                            input: k,
                            outputs: sources(nodes, &mut |f, o| {
                                if nodes[i].has_rows() {
                                    check(f, o, i, k)
                                } else {
                                    can_connect(nodes, f, i)
                                }
                            }),
                        },
                    },
                    Some(Hit::Body(i)) => {
                        out.select = nodes[i].stmt;
                        let k = key(&nodes[i]);
                        if !self.selection.contains(&k) {
                            if !shift {
                                self.selection.clear();
                            }
                            for j in crate::instances::group(&first, i) {
                                self.selection.insert(key(&nodes[j]));
                            }
                        }
                        Drag::Move {
                            keys: nodes
                                .iter()
                                .map(key)
                                .filter(|k| self.selection.contains(k))
                                .collect(),
                            delta: Vec2::ZERO,
                        }
                    }
                    None => {
                        let at = self.view.to_canvas(origin, press.unwrap_or(origin));
                        Drag::Select {
                            from: at,
                            to: at,
                            mode: SelectMode::of(
                                shift,
                                self.press_ctrl || ui.input(|i| i.modifiers.command),
                            ),
                        }
                    }
                })
            } else {
                None
            };
        }
        let view = self.view;
        match &mut self.drag {
            Some(Drag::Pan) => self.view.pan += resp.drag_delta(),
            Some(Drag::Move { delta, .. }) => *delta += resp.drag_delta() / view.zoom,
            Some(Drag::Select { to, .. }) => {
                if let Some(p) = pointer {
                    *to = view.to_canvas(origin, p);
                }
            }
            _ => {}
        }
        if let Some(Drag::Move { keys, delta }) = &self.drag {
            // Only the moved nodes: a `uv` node stays unless it is moved
            // itself (#170).
            for (i, n) in nodes.iter().enumerate() {
                if keys.contains(&key(n)) {
                    rects[i] = base[i].translate(*delta);
                }
            }
        }
        // Esc drops a wire being dragged: nothing changes. egui ends the drag
        // in the same frame, so this must come before the drop is handled.
        if matches!(
            self.drag,
            Some(Drag::Connect(..) | Drag::Detach { .. } | Drag::ConnectIn { .. })
        ) && ui.input(|i| i.key_pressed(Key::Escape))
        {
            self.drag = None;
        }
        if resp.drag_stopped() {
            match self.drag.take() {
                Some(Drag::Connect(from, k, targets)) if from < nodes.len() => {
                    match pointer.and_then(|p| drop_at(&self.view, p, &rects)) {
                        Some(Hit::Input(to, input)) if nodes[to].has_rows() => {
                            match targets.get(&(to, input)) {
                                Some(Ok(())) => {
                                    out.wire = Some(Wire::Port {
                                        from,
                                        out: k,
                                        to,
                                        input,
                                    })
                                }
                                Some(Err(e)) => out.refused = Some(e.clone()),
                                None => {}
                            }
                        }
                        Some(h) if h.node() != from => match can_connect(nodes, from, h.node()) {
                            Ok(()) => {
                                out.wire = Some(Wire::Connect {
                                    from,
                                    out: k,
                                    to: h.node(),
                                })
                            }
                            Err(e) => out.refused = Some(e),
                        },
                        // On empty canvas (#86): the palette, from this
                        // port, adds a node at the drop point wired from it.
                        None => {
                            if let Some(p) = pointer.filter(|p| rect.contains(*p)) {
                                let at = self.view.to_canvas(origin, p);
                                self.open_palette(nodes, p, at, Some((from, k)));
                            }
                        }
                        _ => {}
                    }
                }
                Some(Drag::Detach {
                    node, from: (f, o), ..
                }) if node < nodes.len() && f < nodes.len() && !nodes[node].has_rows() => {
                    // A plain node's wire (#56): dropped on empty canvas it
                    // is unplugged; on an output, that output replaces it as
                    // the source input (the M5 rule). Elsewhere it snaps back.
                    if let Some(p) = pointer.filter(|p| rect.contains(*p)) {
                        match drop_at(&self.view, p, &rects) {
                            None => {
                                out.wire = Some(Wire::Unplug {
                                    from: f,
                                    out: o,
                                    to: node,
                                })
                            }
                            Some(h) => {
                                if let Some((src, k)) = output_of(nodes, h)
                                    && (src, k) != (f, o)
                                {
                                    match can_connect(nodes, src, node) {
                                        Ok(()) => {
                                            out.wire = Some(Wire::Connect {
                                                from: src,
                                                out: k,
                                                to: node,
                                            })
                                        }
                                        Err(e) => out.refused = Some(e),
                                    }
                                }
                            }
                        }
                    }
                }
                Some(Drag::Detach {
                    node,
                    input,
                    targets,
                    ..
                }) if node < nodes.len() => {
                    // Dropped on empty canvas: disconnect; on another block
                    // input: move there. Anywhere else the wire snaps back.
                    if let Some(p) = pointer.filter(|p| rect.contains(*p)) {
                        match drop_at(&self.view, p, &rects) {
                            None => out.wire = Some(Wire::Disconnect { node, input }),
                            Some(Hit::Input(to, to_input)) if (to, to_input) != (node, input) => {
                                match targets.get(&(to, to_input)) {
                                    Some(Ok(())) => {
                                        out.wire = Some(Wire::Move {
                                            node,
                                            input,
                                            to,
                                            to_input,
                                        })
                                    }
                                    Some(Err(e)) => out.refused = Some(e.clone()),
                                    None => {}
                                }
                            }
                            _ => {}
                        }
                    }
                }
                Some(Drag::ConnectIn {
                    node,
                    input,
                    outputs,
                }) if node < nodes.len() => {
                    let over = pointer.and_then(|p| hit_at(&self.view, p, &rects));
                    // On empty canvas, from a vec2 input (#97): the palette
                    // of the implicit values, `uv` first, wired into it.
                    if over.is_none()
                        && takes_implicit(&nodes[node], input)
                        && let Some(p) = pointer.filter(|p| rect.contains(*p))
                    {
                        let at = self.view.to_canvas(origin, p);
                        self.open_palette_into(nodes, rects[node].min, p, at, (node, input));
                    }
                    if let Some((from, k)) = over.and_then(|h| output_of(nodes, h)) {
                        match outputs.get(&(from, k)) {
                            Some(Ok(())) if nodes[node].has_rows() => {
                                out.wire = Some(Wire::Port {
                                    from,
                                    out: k,
                                    to: node,
                                    input,
                                })
                            }
                            Some(Ok(())) => {
                                out.wire = Some(Wire::Connect {
                                    from,
                                    out: k,
                                    to: node,
                                })
                            }
                            Some(Err(e)) => out.refused = Some(e.clone()),
                            None => {}
                        }
                    }
                }
                Some(Drag::Move { keys, delta }) if delta != Vec2::ZERO => {
                    (out.place, out.instances) = self.release_move(graph, &base, &keys, delta);
                }
                Some(Drag::Select { from, to, mode }) => {
                    let r = Rect::from_two_pos(from, to);
                    let touched = nodes
                        .iter()
                        .enumerate()
                        .filter(|&(i, _)| rects[i].intersects(r))
                        .map(|(_, n)| key(n));
                    box_select(&mut self.selection, touched, mode);
                }
                _ => {}
            }
            // A wire from a transient node saves it as the consumer's own
            // instance, where it stands (#97).
            if let Some(Wire::Port { from, to, .. } | Wire::Connect { from, to, .. }) = out.wire {
                out.adopt = adopt(nodes, &rects, from, to);
            }
        }

        let connecting_now = matches!(self.drag, Some(Drag::Connect(..) | Drag::Detach { .. }));
        let hover = if resp.hovered() || self.drag.is_some() {
            pointer.filter(|p| rect.contains(*p)).and_then(|p| {
                if connecting_now {
                    drop_at(&self.view, p, &rects)
                } else {
                    hit_at(&self.view, p, &rects)
                }
            })
        } else {
            None
        };
        // The wire under the pointer (#56), when no node or port is: within
        // a few pixels of its curve.
        let wire_hover = match (hover, pointer, &self.drag) {
            (None, Some(p), None) if resp.hovered() && rect.contains(p) => {
                let z = self.view.zoom;
                let paths: Vec<Vec<Pos2>> = graph
                    .edges
                    .iter()
                    .map(|e| {
                        let (f, t) = (&nodes[e.from], &nodes[e.to]);
                        let a = self
                            .view
                            .to_screen(origin, out_port(f, rects[e.from], e.out, 1.0));
                        let b = self
                            .view
                            .to_screen(origin, in_port(t, rects[e.to], e.input, 1.0));
                        // Only wires whose curve can come near the pointer
                        // are flattened (#41).
                        if wire_bounds(a, b, z).expand(WIRE_SLOP).contains(p) {
                            wire_points(a, b, z)
                        } else {
                            Vec::new()
                        }
                    })
                    .collect();
                nearest_wire(&paths, p, WIRE_SLOP)
            }
            _ => None,
        };
        if resp.drag_started() || resp.clicked() || resp.secondary_clicked() {
            self.wire_sel = None;
        }
        // An `out`'s eye or size readout (#152, #215), over the node's
        // selection.
        let control = pointer
            .filter(|_| resp.clicked() && !graph.stale && !graph.recovered)
            .and_then(|p| out_control_at(nodes, &rects, self.view, origin, p));
        if let Some((i, c)) = control {
            let n = &nodes[i];
            if let (Some(stmt), Some(o)) = (n.stmt, &n.out) {
                match c {
                    OutControl::Eye => {
                        out.op = Some(NodeOp::Export {
                            stmt,
                            on: !o.export,
                        });
                    }
                    OutControl::Size => self.open_attr(AttrEdit::Size {
                        key: key(n),
                        buf: o.size.map(size_field).unwrap_or_default(),
                        fresh: true,
                    }),
                }
            }
        } else if resp.clicked()
            && let Some(w) = wire_hover
            && alt
        {
            // Alt+click (#206): what Del does to a selected wire.
            out.wire = Some(remove_wire(nodes, &graph.edges[w]));
        } else if resp.clicked()
            && let Some(w) = wire_hover
        {
            self.wire_sel = Some(wire_key(nodes, &graph.edges[w]));
            if !shift {
                self.selection.clear();
            }
        } else if resp.clicked() {
            match hover {
                Some(h) if shift => {
                    let on = !self.selection.contains(&key(&nodes[h.node()]));
                    for j in crate::instances::group(&first, h.node()) {
                        let k = key(&nodes[j]);
                        if on {
                            self.selection.insert(k);
                        } else {
                            self.selection.remove(&k);
                        }
                    }
                }
                Some(h) => {
                    out.select = nodes[h.node()].stmt;
                    self.selection.clear();
                    self.selection.insert(key(&nodes[h.node()]));
                }
                None if shift => {}
                None => self.selection.clear(),
            }
        }
        if resp.double_clicked()
            && let Some(Hit::Body(i) | Hit::Input(i, _)) = hover
        {
            out.expand = Some((i, Expand::Code));
        }
        if resp.secondary_clicked() {
            self.menu = hover.map(Hit::node);
            // A row with wires, or a read-only expression chip (#173).
            self.menu_input = match hover {
                Some(Hit::Input(i, k))
                    if graph.edges.iter().any(|e| e.to == i && e.input == k)
                        || nodes[i]
                            .inputs
                            .get(k)
                            .is_some_and(|p| matches!(p.binding, Binding::Chip(_))) =>
                {
                    Some((i, k))
                }
                _ => None,
            };
            self.menu_wire = wire_hover.map(|w| wire_key(nodes, &graph.edges[w]));
            if let Some(w) = wire_hover {
                // Right-clicking a wire selects it, too.
                self.wire_sel = Some(wire_key(nodes, &graph.edges[w]));
            }
            if let Some(p) = pointer {
                self.menu_at = self.view.to_canvas(origin, p);
            }
        }
        let (connecting, targets) = match &self.drag {
            Some(Drag::Connect(i, k, t)) if *i < nodes.len() => (Some((*i, *k)), Some(t)),
            Some(Drag::Detach { node, targets, .. }) if *node < nodes.len() => {
                (None, Some(targets))
            }
            _ => (None, None),
        };
        let detaching = match self.drag {
            Some(Drag::Detach {
                node, input, from, ..
            }) if node < nodes.len() => Some((node, input, from)),
            _ => None,
        };
        let (pulling, outputs) = match &self.drag {
            Some(Drag::ConnectIn {
                node,
                input,
                outputs,
            }) if *node < nodes.len() => (Some((*node, *input)), Some(outputs)),
            _ => (None, None),
        };
        let fits = |m: Option<&Targets>, at: (usize, usize)| {
            m.and_then(|m| m.get(&at)).is_some_and(|r| r.is_ok())
        };
        // The node a wire would be dropped on, and whether it may be: on a
        // block input port, what the check said; on a node body, the M5 rule;
        // for a wire pulled from an input, on an output, what the check said.
        let drop = match (connecting, detaching, pulling) {
            (Some((f, _)), _, _) => match hover {
                Some(Hit::Input(t, k)) if nodes[t].has_rows() => Some((t, fits(targets, (t, k)))),
                Some(h) => {
                    (h.node() != f).then(|| (h.node(), can_connect(nodes, f, h.node()).is_ok()))
                }
                None => None,
            },
            (_, Some((n, k, _)), _) => match hover {
                Some(Hit::Input(t, j)) if (t, j) != (n, k) => Some((t, fits(targets, (t, j)))),
                _ => None,
            },
            (_, _, Some(_)) => hover
                .and_then(|h| output_of(nodes, h))
                .map(|(f, o)| (f, fits(outputs, (f, o)))),
            _ => None,
        };
        let icon = match (&self.drag, hover) {
            (Some(Drag::Pan | Drag::Move { .. }), _) => Some(CursorIcon::Grabbing),
            (Some(Drag::Connect(..) | Drag::Detach { .. } | Drag::ConnectIn { .. }), _)
                if drop.is_some_and(|(_, ok)| !ok) =>
            {
                Some(CursorIcon::NotAllowed)
            }
            (
                Some(
                    Drag::Connect(..)
                    | Drag::Detach { .. }
                    | Drag::ConnectIn { .. }
                    | Drag::Select { .. },
                ),
                _,
            )
            | (None, Some(Hit::Output(..) | Hit::Input(..))) => Some(CursorIcon::Crosshair),
            (None, Some(_)) => Some(CursorIcon::Grab),
            (None, None) if wire_hover.is_some() => Some(CursorIcon::PointingHand),
            (None, None) => None,
        };
        if let Some(icon) = icon {
            ui.ctx().set_cursor_icon(icon);
        }

        // ---- drawing ------------------------------------------------------
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, CornerRadius::ZERO, CANVAS_BG);
        self.draw_grid(&painter, rect);
        let view = self.view;
        let z = view.zoom;
        let screen: Vec<Rect> = rects
            .iter()
            .map(|&r| view.rect_to_screen(origin, r))
            .collect();
        // The node at the code cursor (#163): a dashed ring, never amber.
        let is_sel = |i: usize| selected.is_some() && nodes[i].stmt == selected;
        let picked: Vec<bool> = nodes
            .iter()
            .map(|n| self.selection.contains(&key(n)))
            .collect();
        let wire_sel = self.wire_sel.as_ref().and_then(|k| find_wire(graph, k));
        // Thumbnails go under every wire and node (#163), so one never hides
        // a wire, another node's border, error marks or port highlights.
        for (i, n) in nodes.iter().enumerate() {
            crate::thumbs::draw(ui.ctx(), &painter, n, screen[i], z);
        }
        for hot_pass in [false, true] {
            for (ei, e) in graph.edges.iter().enumerate() {
                let picked_wire = wire_sel == Some(ei);
                let hovered_wire = wire_hover == Some(ei);
                let hot = is_sel(e.to) || is_sel(e.from) || picked_wire || hovered_wire;
                let pulled = detaching
                    .is_some_and(|(n, k, f)| e.to == n && e.input == k && (e.from, e.out) == f);
                if hot != hot_pass || pulled {
                    continue;
                }
                let (f, t) = (&nodes[e.from], &nodes[e.to]);
                // Secondary wires (params, `uv`) are dashed and dimmer (#42);
                // highlighted, they are drawn at full strength, still dashed.
                let dashed = crate::graph::secondary(nodes, e);
                let ty = f.outputs.get(e.out).and_then(|p| p.ty);
                let stroke = if hovered_wire && alt_now {
                    // Alt+click would disconnect it (#206).
                    Stroke::new(2.5, ERROR)
                } else if picked_wire {
                    Stroke::new(2.5, ACCENT)
                } else if hovered_wire {
                    Stroke::new(2.0, theme::type_color(ty))
                } else if hot {
                    Stroke::new(2.0, theme::CURSOR)
                } else {
                    wire_stroke(theme::type_color(ty), dashed)
                };
                let (a, b) = (
                    out_port(f, screen[e.from], e.out, z),
                    in_port(t, screen[e.to], e.input, z),
                );
                // Wires wholly off the canvas are not drawn at all (#41).
                if !wire_visible(a, b, z, stroke.width, rect) {
                    continue;
                }
                draw_wire(&painter, a, b, z, stroke, dashed);
            }
        }
        if let (Some((i, k)), Some(p)) = (connecting, pointer) {
            let color = if drop.is_some_and(|(_, ok)| !ok) {
                ERROR
            } else {
                ACCENT
            };
            painter.add(wire_shape(
                out_port(&nodes[i], screen[i], k, z),
                p,
                z,
                Stroke::new(2.0, color),
            ));
        }
        if let (Some((_, _, (f, k))), Some(p)) = (detaching, pointer) {
            // Over empty canvas the wire will be removed: draw it dimmed.
            let stroke = if hover.is_none() {
                Stroke::new(1.5, DIM)
            } else if drop.is_some_and(|(_, ok)| !ok) {
                Stroke::new(2.0, ERROR)
            } else {
                Stroke::new(2.0, ACCENT)
            };
            painter.add(wire_shape(
                out_port(&nodes[f], screen[f], k, z),
                p,
                z,
                stroke,
            ));
        }
        if let (Some((n, k)), Some(p)) = (pulling, pointer) {
            let color = if drop.is_some_and(|(_, ok)| !ok) {
                ERROR
            } else {
                ACCENT
            };
            painter.add(wire_shape(
                p,
                in_port(&nodes[n], screen[n], k, z),
                z,
                Stroke::new(2.0, color),
            ));
        }
        let name_font = FontId::new(theme::FONT_SIZE * z, FontFamily::Monospace);
        let sub_font = FontId::new((theme::FONT_SIZE - 2.0) * z, FontFamily::Monospace);
        let port_font = FontId::new((theme::FONT_SIZE - 1.0) * z, FontFamily::Monospace);
        let port_ch = ui.ctx().fonts_mut(|f| f.glyph_width(&port_font, 'M'));
        let name_ch = ui.ctx().fonts_mut(|f| f.glyph_width(&name_font, 'M'));
        let radius = (RADIUS * z).round().clamp(1.0, 255.0) as u8;
        let text_ok = z * theme::FONT_SIZE >= 4.0;
        // Inline literal widgets, drawn and handled after the nodes.
        // Read-only (labels and plain colour chips) while there is a parse
        // error, like the params pane (#49).
        let live = z >= widgets::MIN_ZOOM && !graph.stale && !graph.recovered;
        let mut lit_widgets: Vec<(usize, usize, Rect)> = Vec::new();
        // Marks drawn again over the inline widgets (#176): a node's
        // selection, hover or drop outline (with its inner error border) and
        // the code cursor's ring.
        let mut marks: Vec<NodeMark> = Vec::new();
        // The pass badge under the pointer, for its tooltip.
        let mut badge_tip: Option<(usize, Pos2)> = None;
        // An `out`'s eye or size readout under the pointer (#152, #215).
        let mut out_tip: Option<(usize, OutControl, Pos2)> = None;
        // A parse error: the controls do not write.
        let live_off = graph.stale || graph.recovered;
        for (i, n) in nodes.iter().enumerate() {
            let r = screen[i];
            if !r.expand(40.0 * z).intersects(rect) {
                continue;
            }
            let hovered = hover.is_some_and(|h| h.node() == i);
            let dropping = drop.filter(|&(t, _)| t == i).map(|(_, ok)| ok);
            // Hover and wire drags get a neutral border (#142): amber is the
            // selection only.
            let hot = hovered
                || dropping == Some(true)
                || connecting.is_some_and(|(f, _)| f == i)
                || pulling.is_some_and(|(n, _)| n == i);
            // The kind colour shows as a stripe along the left edge: paint the
            // whole box in it, then cover all but the stripe with the fill.
            // A node with errors has an ERROR stripe as well as the dot in
            // its header.
            // A `#[color]` (#40) takes the stripe and tints the header (or
            // a compact node's whole box), muted towards the fill.
            let stripe = match (n.error, n.tint) {
                (true, _) => ERROR,
                (false, Some(t)) => tint_stripe(t),
                (false, None) => kind_color(n),
            };
            painter.rect_filled(r, CornerRadius::same(radius), stripe);
            let inner = r.with_min_x(r.left() + (STRIPE * z).max(2.0));
            let right = CornerRadius {
                nw: 0,
                sw: 0,
                ne: radius,
                se: radius,
            };
            painter.rect_filled(inner, right, NODE_FILL);
            if let Some(t) = n.tint {
                let fill = tint_fill(t);
                if n.has_rows() && !n.collapsed {
                    let head = inner.with_max_y(r.top() + HEADER_H * z);
                    let ne = CornerRadius {
                        nw: 0,
                        sw: 0,
                        ne: radius,
                        se: 0,
                    };
                    painter.rect_filled(head, ne, fill);
                } else {
                    painter.rect_filled(inner, right, fill);
                }
            }
            let border = if dropping == Some(false) {
                Stroke::new(1.5, ERROR)
            } else if picked[i] {
                Stroke::new(2.0, ACCENT)
            } else if dropping == Some(true) {
                Stroke::new(1.5, theme::NODE_HOVER)
            } else if hot {
                Stroke::new(1.0, theme::NODE_HOVER)
            } else if n.error {
                Stroke::new(1.5, ERROR.gamma_multiply(0.8))
            } else {
                Stroke::new(1.0, NODE_BORDER)
            };
            let mark = NodeMark {
                rect: r,
                radius,
                // The plain border needs no second pass.
                border: (border != Stroke::new(1.0, NODE_BORDER)).then_some(border),
                error: n.error && (border.color == ACCENT || border.color == theme::NODE_HOVER),
                ring: is_sel(i),
            };
            mark.paint(&painter, true);
            if mark.border.is_some() || mark.ring {
                marks.push(mark);
            }
            let header_y = r.top() + title_band(n) * 0.5 * z;
            let renaming = self.renaming.as_ref().is_some_and(|rn| rn.key == key(n));
            if text_ok && !renaming {
                painter.text(
                    pos2(r.left() + (STRIPE + PAD) * z, header_y),
                    Align2::LEFT_CENTER,
                    fit_name(&n.name, title_room(n, r, z), name_ch).as_ref(),
                    name_font.clone(),
                    if picked[i] {
                        ACCENT
                    } else if n.out.as_ref().is_some_and(|o| !o.export) {
                        // Preview-only (#152).
                        DIM
                    } else {
                        TEXT
                    },
                );
            }
            if n.error {
                painter.circle_filled(
                    pos2(r.right() - DOT_X * z, header_y),
                    (3.0 * z).max(1.5),
                    ERROR,
                );
            }
            // Calls a multi-pass builtin (#79, #163): the stacked-layers
            // badge in its own slot right of the title, left of the error
            // dot's place; hovering it says what it means.
            if text_ok
                && !n.multipass.is_empty()
                && let Some(b) = badge_rect(n, r, z)
            {
                draw_badge(&painter, b, z);
                if pointer.is_some_and(|p| b.expand(2.0).contains(p)) {
                    badge_tip = Some((i, pointer.unwrap_or(b.center())));
                }
            }
            // An `out`'s size readout and export eye (#152, #215).
            if text_ok
                && let (Some(o), Some(e), Some(sr)) =
                    (&n.out, eye_rect(n, r, z), size_rect(n, r, z))
            {
                let free = self.drag.is_none() && !live_off;
                let on_eye = free && pointer.is_some_and(|p| e.expand(2.0 * z).contains(p));
                let on_size = free && pointer.is_some_and(|p| sr.contains(p));
                draw_eye(&painter, e, o.export, on_eye, z);
                let color = if on_size {
                    ACCENT
                } else if o.size.is_some() && o.export {
                    TEXT
                } else {
                    DIM
                };
                painter.text(
                    sr.right_center(),
                    Align2::RIGHT_CENTER,
                    size_readout(o),
                    sub_font.clone(),
                    color,
                );
                if let Some(p) = pointer.filter(|_| on_eye || on_size) {
                    let c = if on_eye {
                        OutControl::Eye
                    } else {
                        OutControl::Size
                    };
                    out_tip = Some((i, c, p));
                }
            }
            if n.has_rows() && !n.collapsed {
                let y = r.top() + HEADER_H * z;
                painter.line_segment(
                    [
                        pos2(r.left() + (STRIPE * z).max(2.0), y),
                        pos2(r.right(), y),
                    ],
                    Stroke::new(1.0, NODE_BORDER),
                );
            }
            if z >= 0.5
                && let Some(s) = subtitles.get(i)
                && !s.is_empty()
            {
                // Below the code cursor's ring (#163) at every zoom.
                painter.text(
                    subtitle_anchor(r, z),
                    Align2::CENTER_TOP,
                    s,
                    sub_font.clone(),
                    DIM,
                );
            }
            let port_r = (PORT_R * z).max(2.0);
            let port = |at: Pos2, p: &Port, lit: bool, hollow: bool| {
                let c = theme::type_color(p.ty);
                if lit {
                    painter.circle(at, port_r, ACCENT, Stroke::new(1.0, CANVAS_BG));
                } else if hollow {
                    painter.circle(at, port_r - 0.5, NODE_FILL, Stroke::new(1.5, c));
                } else {
                    painter.circle(at, port_r, c, Stroke::new(1.0, CANVAS_BG));
                }
            };
            for (k, p) in n.inputs.iter().enumerate() {
                let at = in_port(n, r, k, z);
                // While a wire is dragged, block inputs show whether they
                // take it: ringed when compatible, dimmed when not.
                let fit = targets.and_then(|t| t.get(&(i, k))).map(|r| r.is_ok());
                let over = hover == Some(Hit::Input(i, k));
                // The input a wire is being pulled off is not a target.
                let fit = fit.filter(|_| detaching.is_none_or(|(n, j, _)| (n, j) != (i, k)));
                let lit = match fit {
                    Some(ok) => over && ok,
                    None => over || (dropping == Some(true) && !n.per_port()),
                };
                let hollow = p.binding != Binding::Wire;
                match fit {
                    Some(false) => {
                        let c = theme::type_color(p.ty).gamma_multiply(0.25);
                        painter.circle(at, port_r * 0.8, NODE_FILL, Stroke::new(1.0, c));
                    }
                    Some(true) if !lit => {
                        painter.circle_stroke(at, port_r + 3.0 * z, Stroke::new(1.5, ACCENT));
                        port(at, p, false, hollow);
                    }
                    _ => port(at, p, lit, hollow),
                }
                let label = if fit == Some(false) {
                    DIM.gamma_multiply(0.6)
                } else {
                    TEXT
                };
                if n.has_rows() && !n.collapsed && text_ok {
                    let x = r.left() + (STRIPE + PAD) * z;
                    painter.text(
                        pos2(x, at.y),
                        Align2::LEFT_CENTER,
                        &p.name,
                        port_font.clone(),
                        label,
                    );
                    // Values start on one column down the node (#156).
                    let value_x = x + value_col(n) * port_ch;
                    if live && let Some(w) = widget_rect(n, rects[i], k, pch) {
                        lit_widgets.push((i, k, view.rect_to_screen(origin, w)));
                    } else if let Binding::Chip(t) = &p.binding {
                        // A read-only expression chip (#85).
                        let text = cut(t, BINDING_CHARS);
                        let w = (text.chars().count() as f32 + 1.0) * port_ch;
                        let chip = Rect::from_min_size(
                            pos2(value_x, at.y - (PORT_ROW * 0.5 - 2.0) * z),
                            vec2(w, (PORT_ROW - 4.0) * z),
                        );
                        painter.rect(
                            chip,
                            CornerRadius::same(3),
                            NODE_FILL,
                            Stroke::new(1.0, NODE_BORDER),
                            StrokeKind::Inside,
                        );
                        painter.text(
                            chip.center(),
                            Align2::CENTER_CENTER,
                            text,
                            port_font.clone(),
                            DIM,
                        );
                    } else if let Some(b) = binding_label(p) {
                        let c = if matches!(p.binding, Binding::Default(_)) {
                            DIM.gamma_multiply(0.7)
                        } else if matches!(p.binding, Binding::Placeholder(_)) {
                            DIM.gamma_multiply(0.5)
                        } else {
                            DIM
                        };
                        painter.text(
                            pos2(value_x, at.y),
                            Align2::LEFT_CENTER,
                            b.trim_start(),
                            port_font.clone(),
                            c,
                        );
                    }
                }
            }
            // The swatch strip: a widget per colour literal (#50); plain
            // colour chips when zoomed out.
            for (j, s) in n.swatches.iter().enumerate() {
                let Some(w) = swatch_rect(n, rects[i], j) else {
                    break;
                };
                let w = view.rect_to_screen(origin, w);
                if s.per_pixel {
                    // A constructor with a wired argument (#98): per-pixel,
                    // no picker.
                    painter.rect(
                        w,
                        1.0,
                        NODE_FILL,
                        Stroke::new(1.0, NODE_BORDER),
                        StrokeKind::Inside,
                    );
                    painter.line_segment(
                        [w.left_bottom(), w.right_top()],
                        Stroke::new(1.0, NODE_BORDER),
                    );
                    // The label goes beside the box (it is wider than a
                    // swatch), when nothing follows it in the strip.
                    if z >= 0.5 && j + 1 == n.swatches.len() {
                        painter.text(
                            pos2(w.right() + 3.0 * z, w.center().y),
                            Align2::LEFT_CENTER,
                            "per-pixel",
                            FontId::monospace((9.0 * z).max(6.0)),
                            DIM,
                        );
                    }
                    if live && pointer.is_some_and(|p| w.contains(p)) && ui.rect_contains_pointer(w)
                    {
                        egui::Tooltip::always_open(
                            ui.ctx().clone(),
                            ui.layer_id(),
                            Id::unique(("isoline-per-pixel", i, j)),
                            egui::PopupAnchor::Pointer,
                        )
                        .show(|ui| {
                            ui.label("per-pixel: an argument is wired, so the colour varies per pixel and the picker is off; edit the literal rows");
                        });
                    }
                } else if live {
                    lit_widgets.push((i, swatch_slot(n, j), w));
                } else {
                    painter.rect_filled(w, 1.0, rgba_color(s.hex.rgba));
                }
            }
            for (k, p) in n.outputs.iter().enumerate() {
                let at = out_port(n, r, k, z);
                let over = hover == Some(Hit::Output(i, k));
                let lit = over || connecting == Some((i, k));
                // While a wire is pulled from an input, outputs show whether
                // they may feed it, as inputs do for a wire from an output.
                match outputs.and_then(|t| t.get(&(i, k))).map(|r| r.is_ok()) {
                    Some(false) => {
                        let c = theme::type_color(p.ty).gamma_multiply(0.25);
                        painter.circle(at, port_r * 0.8, NODE_FILL, Stroke::new(1.0, c));
                    }
                    Some(true) if !over => {
                        painter.circle_stroke(at, port_r + 3.0 * z, Stroke::new(1.5, ACCENT));
                        port(at, p, false, false);
                    }
                    _ => port(at, p, lit, false),
                }
                if n.is_block() && !n.collapsed && text_ok {
                    painter.text(
                        pos2(r.right() - PAD * z, at.y),
                        Align2::RIGHT_CENTER,
                        &p.name,
                        port_font.clone(),
                        TEXT,
                    );
                }
            }
        }
        // The type of the port under the pointer, or why a dragged wire
        // can't go there.
        let refusal = match hover {
            Some(Hit::Input(t, k)) => match targets.and_then(|m| m.get(&(t, k))) {
                Some(Err(e)) if detaching.is_none_or(|(n, j, _)| (n, j) != (t, k)) => {
                    Some(e.clone())
                }
                _ => None,
            },
            Some(h) => match output_of(nodes, h).and_then(|o| outputs?.get(&o)) {
                Some(Err(e)) => Some(e.clone()),
                _ => None,
            },
            None => None,
        };
        // No tip while a menu or popup is open: it would cover the menu's
        // first entries (a port's "disconnect", #56).
        let popup = self.menu_open || resp.secondary_clicked() || ui.ctx().any_popup_open();
        if let (Some(h), Some(p)) = (hover, pointer)
            && !popup
            && let Some(tip) = refusal.or_else(|| port_tip(graph, h))
        {
            draw_tip(ui, p, tip, "isoline-port-tip");
        }
        // The multi-pass badge says what it means (#163), instead of the
        // node's help.
        if let Some((i, p)) = badge_tip
            && !popup
        {
            let n = &nodes[i];
            let tip = isoline_edit::passes::badge_tip(&n.multipass, n.pass.as_deref());
            draw_tip(ui, p, tip, "isoline-badge-tip");
        }
        if let Some((i, c, p)) = out_tip
            && !popup
            && let Some(o) = &nodes[i].out
        {
            let tip = match (c, o.export, o.size) {
                (OutControl::Eye, true, _) => {
                    "exported by build, F5 and Export · click: preview-only".to_string()
                }
                (OutControl::Eye, false, _) => {
                    "preview-only: build, F5 and Export skip it · click: export".to_string()
                }
                (OutControl::Size, _, Some((w, h))) => {
                    format!("exported at {w}×{h} · click to change")
                }
                (OutControl::Size, _, None) => {
                    "exported at the bake size · click to give it its own".to_string()
                }
            };
            draw_tip(ui, p, tip, "isoline-out-tip");
        }
        // On a path row (#99) the row's own hint (the whole path) shows
        // instead of the node's help.
        let on_path = pointer
            .and_then(|p| {
                path_row_at(&lit_widgets, p, |i, k| {
                    nodes[i].inputs.get(k).is_some_and(|q| q.path.is_some())
                })
            })
            .is_some();
        // A node's help (#40): after the usual hover delay, with the
        // pointer at rest on its body, never while dragging or pressing.
        if let (Some(Hit::Body(i)), Some(p), None) = (hover, pointer, &self.drag)
            && !popup
            && !on_path
            && badge_tip.is_none()
            && out_tip.is_none()
            && self.attr_edit.is_none()
            && !ui.input(|i| i.pointer.any_down())
        {
            let delay = ui.style().interaction.tooltip_delay;
            let still = ui.input(|i| i.pointer.time_since_last_movement());
            if still < delay {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_secs_f32(delay - still));
            } else if let Some(t) = tip(i) {
                draw_tip(ui, p, t, "isoline-node-tip");
            }
        }
        self.literal_widgets(
            ui,
            &painter,
            rect,
            nodes,
            &lit_widgets,
            &port_font,
            &mut out,
        );
        // Over the widgets (#176): the outlines, the code cursor's ring and
        // the marquee, so a value field never covers them.
        for m in &marks {
            m.paint(&painter, false);
        }
        if let Some(Drag::Select { from, to, .. }) = self.drag {
            let r = Rect::from_two_pos(view.to_screen(origin, from), view.to_screen(origin, to));
            painter.rect(
                r,
                CornerRadius::ZERO,
                ACCENT.gamma_multiply(0.08),
                Stroke::new(1.0, ACCENT),
                StrokeKind::Inside,
            );
        }
        // Files dropped from the OS (#99): onto a path row, or new nodes.
        let dropped: Vec<std::path::PathBuf> = ui.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        if !dropped.is_empty() {
            // Read at the drop itself (#119): egui's pointer is stale after
            // an OS drag.
            let at = crate::droppos::drop_pos(ui.ctx())
                .filter(|p| rect.contains(*p))
                .unwrap_or(rect.center());
            let onto = path_row_at(&lit_widgets, at, |i, k| {
                nodes[i].inputs.get(k).is_some_and(|p| p.path.is_some())
            });
            let c = self.view.to_canvas(origin, at);
            out.drop_files = Some(DropFiles {
                files: dropped,
                at: (c.x, c.y),
                onto,
            });
        }
        self.add_node_ui(ui, &resp, rect, nodes, &screen, hover, pointer, &mut out);
        // From a `uv` node's output, the new node shares it (#169).
        if let Some(a) = out.add.as_mut()
            && let Some((i, _)) = a.from
            && nodes.get(i).is_some_and(|n| n.instance.is_some())
        {
            let p = rects[i].min;
            a.share = Some((
                nodes[i].name.clone(),
                (p.x.round() as i64, p.y.round() as i64),
            ));
        }
        self.clip_keys(ui, graph, &rects, rect, pointer, &mut out);
        self.select_all_key(ui, nodes, &mut out);
        self.node_keys(ui, graph, &rects, selected, &mut out);
        self.rename_ui(ui, nodes, &screen, &name_font, &mut out);
        self.attr_ui(ui, nodes, &screen, &name_font, &mut out);
        self.size_ui(ui, nodes, &screen, &mut out);
        let mut info = format!("graph · {} nodes · {:.0}%", nodes.len(), z * 100.0);
        let n_picked = picked.iter().filter(|&&p| p).count();
        if n_picked > 0 {
            info += &format!(" · {n_picked} selected");
        }
        let n_err = nodes.iter().filter(|n| n.error).count();
        if n_err > 0 {
            info += &format!(" · {n_err} with errors");
        }
        if graph.stale {
            info += " · parse error: can't recover, showing the last good graph";
        } else if graph.recovered {
            info += " · parse error: wiring and adding are off until it is fixed";
        }
        painter.text(
            rect.min + vec2(theme::PAD_PANE + theme::GAP_S, theme::PAD_PANE),
            Align2::LEFT_TOP,
            info,
            theme::mono(),
            if graph.stale { WARNING } else { DIM },
        );
        if nodes.is_empty() {
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                "no nodes · press i to write some isoline",
                theme::mono(),
                DIM,
            );
        }

        // ---- context menu -------------------------------------------------
        let menu = self.menu.filter(|&i| i < nodes.len());
        let menu_input = self.menu_input;
        let menu_wire = self
            .menu_wire
            .as_ref()
            .and_then(|k| find_wire(graph, k))
            .map(|w| graph.edges[w]);
        let mut fit = false;
        let menu_at = (
            placement::snap(self.menu_at.x),
            placement::snap(self.menu_at.y),
        );
        let shown = resp.context_menu(|ui| {
            widgets::menu_keys(ui);
            // Separators only between groups that have entries (#163).
            let mut g = widgets::Groups::default();
            // A wire (#56): remove it, or jump to where it comes from.
            if let Some(e) = menu_wire {
                if g.button(ui, "disconnect       Del").clicked() {
                    out.wire = Some(remove_wire(nodes, &e));
                    ui.close();
                }
                if let Some(s) = nodes[e.from].stmt
                    && g.button(ui, "go to source").clicked()
                {
                    out.select = Some(s);
                    ui.close();
                }
                return;
            }
            let Some(i) = menu else {
                if g.button(ui, "fit view           f").clicked() {
                    fit = true;
                    ui.close();
                }
                // Paste here (#105): the clipboard comes as a paste event.
                if g.button(ui, format!("{:<17}Ctrl+V", "paste")).clicked() {
                    self.paste_at = Some(self.menu_at);
                    ui.ctx()
                        .send_viewport_cmd(egui::ViewportCommand::RequestPaste);
                    ui.close();
                }
                // Every thumbnail at once: a view setting (#86).
                let all = if crate::thumbs::all_hidden(ui.ctx()) {
                    "show all previews  p"
                } else {
                    "hide all previews  p"
                };
                if g.button(ui, all).clicked() {
                    out.toggle_previews = true;
                    ui.close();
                }
                // Add a param or an out where the menu was opened (#47).
                g.group();
                for (name, entry) in palette::IO_ENTRIES {
                    if g.button(ui, format!("add {name}")).clicked() {
                        out.add = Some(AddNode {
                            entry,
                            at: menu_at,
                            from: None,
                            expr: None,
                            share: None,
                        });
                        ui.close();
                    }
                }
                return;
            };
            let n = &nodes[i];
            // A connected input (#56): one entry per wire into it.
            if let Some((mi, k)) = menu_input
                && mi == i
            {
                let feeds: Vec<Edge> = graph
                    .edges
                    .iter()
                    .filter(|e| e.to == i && e.input == k)
                    .copied()
                    .collect();
                for e in &feeds {
                    let label = if feeds.len() == 1 {
                        "disconnect".to_string()
                    } else {
                        format!("disconnect {}", source_label(nodes, e))
                    };
                    if g.button(ui, label).clicked() {
                        out.wire = Some(remove_wire(nodes, e));
                        ui.close();
                    }
                }
                // An expression the node shows read-only (#173), such as a
                // vector that is not one number per component.
                if let (Some(s), Some(Binding::Chip(t))) =
                    (n.stmt, n.inputs.get(k).map(|p| &p.binding))
                    && g.button(ui, "edit in code").clicked()
                {
                    out.edit_code = Some((s, t.clone()));
                    ui.close();
                }
                g.group();
            }
            if let Some(s) = n.stmt
                && g.button(ui, "go to definition").clicked()
            {
                out.select = Some(s);
                ui.close();
            }
            // The `fn`s it calls (#68), which are not nodes.
            for (name, s) in crate::graph::called_fns(graph, i) {
                if g.button(ui, format!("go to fn {name}")).clicked() {
                    out.select = Some(s);
                    ui.close();
                }
            }
            // The whole statement, a block's header and body included (#47).
            if n.stmt.is_some() && g.button(ui, "edit").clicked() {
                out.expand = Some((i, Expand::Whole));
                ui.close();
            }
            // Every node kind that can show a thumbnail (#86).
            if can_preview(n)
                && let Some(s) = n.stmt
            {
                use crate::placement::PreviewAttr;
                let shown = crate::thumbs::previewed_output(ui.ctx(), n);
                if n.outputs.len() > 1 {
                    // One entry per output; the first is plain `preview`.
                    for (o, port) in n.outputs.iter().enumerate() {
                        let b = egui::Button::new(format!("preview {}", port.name));
                        if g.add_enabled(ui, shown != Some(o), b).clicked() {
                            let arg = (o > 0).then(|| port.name.clone());
                            out.preview = Some((s, PreviewAttr::On(arg)));
                            ui.close();
                        }
                    }
                }
                let label = match shown {
                    Some(_) => "hide preview",
                    None if n.outputs.len() > 1 => "",
                    None => "show preview",
                };
                if !label.is_empty() && g.button(ui, label).clicked() {
                    let want = match shown {
                        Some(_) => PreviewAttr::Off,
                        None => PreviewAttr::On(None),
                    };
                    out.preview = Some((s, want));
                    ui.close();
                }
            }
            // Node operations (#17): on the whole selection when the node
            // is part of it.
            if let Some(s) = n.stmt {
                let group = self.targets(nodes, &rects, Some(i));
                let many = group.len() > 1;
                let what = |verb: &str| {
                    if many {
                        format!("{verb} {} nodes", group.len())
                    } else {
                        verb.to_string()
                    }
                };
                // An error node can only be moved, deleted and edited (#49).
                let whole = n.broken.is_none();
                if whole && !many && g.button(ui, "rename           F2").clicked() {
                    self.start_rename(n);
                    ui.close();
                }
                // The node's `#[color]` and `#[doc]` (#40).
                if whole && !many && g.button(ui, "set colour…").clicked() {
                    self.open_attr(AttrEdit::Color {
                        key: key(n),
                        rgba: n.tint.unwrap_or(DEFAULT_TINT),
                        fresh: true,
                    });
                    ui.close();
                }
                if whole && !many && n.tint.is_some() && g.button(ui, "clear colour").clicked() {
                    out.attr = Some(AttrChange::Color { stmt: s, hex: None });
                    ui.close();
                }
                if whole && !many && g.button(ui, "edit doc").clicked() {
                    self.open_attr(AttrEdit::Doc {
                        key: key(n),
                        buf: n.doc.clone().unwrap_or_default(),
                        fresh: true,
                    });
                    ui.close();
                }
                // An `out`'s export settings (#152, #215).
                if whole
                    && !many
                    && let Some(o) = &n.out
                {
                    let label = if o.export {
                        "make preview-only"
                    } else {
                        "export"
                    };
                    if g.button(ui, label).clicked() {
                        out.op = Some(NodeOp::Export {
                            stmt: s,
                            on: !o.export,
                        });
                        ui.close();
                    }
                    if g.button(ui, "export size…").clicked() {
                        self.open_attr(AttrEdit::Size {
                            key: key(n),
                            buf: o.size.map(size_field).unwrap_or_default(),
                            fresh: true,
                        });
                        ui.close();
                    }
                }
                if whole
                    && g
                        .button(ui, format!("{:<17}Ctrl+D", what("duplicate")))
                        .clicked()
                {
                    out.op = Some(NodeOp::Duplicate(group.clone()));
                    ui.close();
                }
                // As text on the clipboard (#105).
                if whole && g.button(ui, format!("{:<17}Ctrl+C", what("copy"))).clicked() {
                    out.op = Some(NodeOp::Copy(group.clone()));
                    ui.close();
                }
                if whole && g.button(ui, format!("{:<17}Ctrl+X", what("cut"))).clicked() {
                    out.op = Some(NodeOp::Cut {
                        items: group.clone(),
                        implicit: Vec::new(),
                    });
                    ui.close();
                }
                if g.button(ui, format!("{:<17}Del", what("delete"))).clicked() {
                    out.op = Some(NodeOp::Delete(group.iter().map(|g| g.0).collect()));
                    ui.close();
                }
                let label = if n.collapsed { "expand" } else { "collapse" };
                if n.has_rows() && g.button(ui, label).clicked() {
                    out.op = Some(NodeOp::Collapse {
                        stmt: s,
                        on: !n.collapsed,
                    });
                    ui.close();
                }
                g.group();
            }
            // An implicit value's node: duplicating places a transient one
            // beside it (#97, #108); deleting a transient one is the
            // canvas's own, deleting a consumer's disconnects it (#108).
            if let Some(id) = n.transient {
                if g.button(ui, format!("{:<17}Ctrl+D", "duplicate")).clicked() {
                    let at = rects[i].min + vec2(0.0, crate::instances::DUPLICATE_STEP);
                    self.add_transient(&n.name, at);
                    out.transients = true;
                    ui.close();
                }
                if g.button(ui, format!("{:<17}Del", "delete")).clicked() {
                    self.remove_transient(id);
                    out.transients = true;
                    ui.close();
                }
            } else if n.kind.is_none() && n.broken.is_none() {
                if g.button(ui, format!("{:<17}Ctrl+D", "duplicate")).clicked() {
                    let at = rects[i].min + vec2(0.0, crate::instances::DUPLICATE_STEP);
                    self.add_transient(&n.name, at);
                    out.transients = true;
                    ui.close();
                }
                if g.button(ui, format!("{:<17}Del", "delete")).clicked() {
                    // A shared node goes for every reader (#169).
                    let first = crate::instances::shared(nodes, &rects);
                    out.delete_implicit.extend(
                        crate::instances::group(&first, i)
                            .into_iter()
                            .filter_map(|j| crate::instances::target(graph, j)),
                    );
                    ui.close();
                }
            }
            // Promote / inline (#16).
            let refactor = match (n.kind, n.stmt) {
                (Some(StmtKind::Let), Some(s)) => Some(("promote to block", NodeOp::Promote(s))),
                (Some(StmtKind::Block), Some(s)) => Some(("inline block", NodeOp::Inline(s))),
                _ => None,
            };
            if let Some((label, op)) = refactor
                && g.button(ui, label).clicked()
            {
                out.op = Some(op);
                ui.close();
            }
            // Materialise / make plain (#79): swap `let` and `pass`.
            let toggle = match (n.kind, n.stmt) {
                (Some(StmtKind::Let), Some(s)) => {
                    Some(("materialise as pass", NodeOp::Materialise(s)))
                }
                (Some(StmtKind::Pass), Some(s)) => Some(("make plain let", NodeOp::MakePlain(s))),
                _ => None,
            };
            if let Some((label, op)) = toggle
                && g
                    .button(ui, label)
                    .on_hover_text(
                        "compute the value once on a grid and sample it (docs/guides/passes.md);                          one undo step",
                    )
                    .clicked()
            {
                out.op = Some(op);
                ui.close();
            }
            // Bypass rewrites a plain statement's value; blocks come with #11.
            if n.stmt.is_some() && !n.is_block() {
                for &d in &n.deps {
                    let dep = &nodes[d];
                    if matches!(dep.kind, Some(StmtKind::Let | StmtKind::Param))
                        && g.button(ui, format!("bypass {}", dep.name)).clicked()
                    {
                        out.wire = Some(Wire::Bypass { node: d, inside: i });
                        ui.close();
                    }
                }
            }
        });
        self.menu_open = shown.is_some();
        if fit {
            self.fit = true;
        }
        out.screen = screen;
        out.hover = hover;
        out
    }

    /// The add-node palette (#13): the `+` on a hovered output port, opening
    /// with a double-click or Tab on empty canvas, and the popup itself.
    #[allow(clippy::too_many_arguments)]
    fn add_node_ui(
        &mut self,
        ui: &mut Ui,
        resp: &egui::Response,
        clip: Rect,
        nodes: &[Node],
        screen: &[Rect],
        hover: Option<Hit>,
        pointer: Option<Pos2>,
        out: &mut Output,
    ) {
        let view = self.view;
        let origin = clip.min;
        let z = view.zoom;
        let index = |nk: &NodeKey| nodes.iter().position(|n| key(n) == *nk);
        let plus_at = |i: usize, k: usize| {
            out_port(&nodes[i], screen[i], k, z) + vec2((PORT_R * z).max(2.0) + PLUS_R + 5.0, 0.0)
        };
        let near = |c: Pos2, r: f32| pointer.is_some_and(|p| p.distance(c) <= r);
        // The `+` shows on a hovered output port and stays while the pointer
        // is on the port or the `+`.
        let keep = self.plus.take().filter(|(nk, k)| {
            index(nk).is_some_and(|i| {
                *k < nodes[i].outputs.len()
                    && (near(plus_at(i, *k), PLUS_R + 6.0)
                        || near(out_port(&nodes[i], screen[i], *k, z), PLUS_R + 6.0))
            })
        });
        self.plus = if self.drag.is_some() || self.palette.is_some() {
            None
        } else {
            match hover {
                Some(Hit::Output(i, k)) => Some((key(&nodes[i]), k)),
                _ => keep,
            }
        };
        let mut open: Option<(Pos2, Option<(usize, usize)>)> = None;
        if let Some((nk, k)) = &self.plus
            && let Some(i) = index(nk)
        {
            let c = plus_at(i, *k);
            if clip.contains(c) {
                let r = ui.interact(
                    Rect::from_center_size(c, Vec2::splat(PLUS_R * 2.0 + 4.0)),
                    Id::unique("isoline-plus"),
                    Sense::click(),
                );
                let painter = ui.painter_at(clip);
                let color = if r.hovered() { ACCENT } else { DIM };
                painter.circle(c, PLUS_R, NODE_FILL, Stroke::new(1.5, color));
                let arm = PLUS_R * 0.55;
                for d in [vec2(arm, 0.0), vec2(0.0, arm)] {
                    painter.line_segment([c - d, c + d], Stroke::new(1.5, color));
                }
                if r.hovered() {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                }
                if r.clicked() {
                    open = Some((c, Some((i, *k))));
                }
            }
        }
        // The `+` on a hovered vec2 input that takes a fresh `uv` (#97), left
        // of the port: the palette of the implicit values, wired into it.
        let plus_in_at = |i: usize, k: usize| {
            in_port(&nodes[i], screen[i], k, z) - vec2((PORT_R * z).max(2.0) + PLUS_R + 5.0, 0.0)
        };
        let keep_in = self.plus_in.take().filter(|(nk, k)| {
            index(nk).is_some_and(|i| {
                takes_implicit(&nodes[i], *k)
                    && (near(plus_in_at(i, *k), PLUS_R + 6.0)
                        || near(in_port(&nodes[i], screen[i], *k, z), PLUS_R + 6.0))
            })
        });
        self.plus_in = if self.drag.is_some() || self.palette.is_some() || open.is_some() {
            None
        } else {
            match hover {
                Some(Hit::Input(i, k)) if takes_implicit(&nodes[i], k) => Some((key(&nodes[i]), k)),
                _ => keep_in,
            }
        };
        let mut open_in: Option<(Pos2, (usize, usize))> = None;
        if let Some((nk, k)) = &self.plus_in
            && let Some(i) = index(nk)
        {
            let c = plus_in_at(i, *k);
            if clip.contains(c) {
                let r = ui.interact(
                    Rect::from_center_size(c, Vec2::splat(PLUS_R * 2.0 + 4.0)),
                    Id::unique("isoline-plus-in"),
                    Sense::click(),
                );
                let painter = ui.painter_at(clip);
                let color = if r.hovered() { ACCENT } else { DIM };
                painter.circle(c, PLUS_R, NODE_FILL, Stroke::new(1.5, color));
                let arm = PLUS_R * 0.55;
                for d in [vec2(arm, 0.0), vec2(0.0, arm)] {
                    painter.line_segment([c - d, c + d], Stroke::new(1.5, color));
                }
                if r.hovered() {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    r.clone()
                        .on_hover_text("a uv node of its own, wired into this input");
                }
                if r.clicked() {
                    open_in = Some((c, (i, *k)));
                }
            }
        }
        if let Some((c, (i, k))) = open_in {
            // The new node goes left of the `+`.
            let at = view.to_canvas(origin, c) + vec2(-130.0, -10.0);
            let corner = view.to_canvas(origin, screen[i].min);
            self.open_palette_into(nodes, corner, c, at, (i, k));
        }
        // Double-click or Tab on empty canvas (Tab only while no text field
        // has the keyboard).
        if self.palette.is_none()
            && open.is_none()
            && resp.hovered()
            && hover.is_none()
            && let Some(p) = pointer.filter(|p| clip.contains(*p))
        {
            // egui's own Tab navigation may have just focused some widget,
            // so only text fields count as having the keyboard.
            let typing = ui.ctx().memory(|m| {
                m.focused().is_some_and(|f| {
                    f == Id::unique("isoline-code")
                        || f == Id::unique("isoline-cmdline")
                        || f == Id::unique(crate::nodecode::NODE_CODE_ID)
                })
            });
            // An open menu (a wire's, over empty canvas) keeps Tab for its
            // own entries (#58).
            let menu = self.menu_open || ui.ctx().any_popup_open();
            let tab = !typing
                && !menu
                && self.lit_type.is_none()
                && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Tab));
            if tab || resp.double_clicked() {
                open = Some((p, None));
            }
        }
        if let Some((p, from)) = open {
            // From a port, the node goes a little to the right of the `+`.
            let shift = if from.is_some() {
                vec2(60.0, -10.0)
            } else {
                Vec2::ZERO
            };
            let at = view.to_canvas(origin, p) + shift;
            self.open_palette(nodes, p, at, from);
        }
        let Some(st) = self.palette.as_mut() else {
            return;
        };
        // The live check of a quick expression, once per query (#87).
        if st.into.is_none()
            && palette::quick_row(&st.query)
            && st.quick.as_ref().is_none_or(|p| p.query != st.query)
        {
            let from = st.from.and_then(|(i, k)| {
                Some(palette::From {
                    src: crate::ports::source(nodes, i, k),
                    ty: nodes.get(i)?.outputs.get(k)?.ty,
                })
            });
            st.quick = Some(crate::quick::preview(&self.text, &st.query, from.as_ref()));
        }
        let at = (placement::snap(st.at.x), placement::snap(st.at.y));
        match palette::show(ui, st, &self.items, clip) {
            palette::Action::Stay => {}
            palette::Action::Close => self.palette = None,
            // An implicit value (#97): from an input, a fresh node wired
            // into it and saved as its own; else a transient node.
            palette::Action::Choose(i)
                if matches!(self.items[i].entry, palette::Entry::Input(_)) =>
            {
                let palette::Entry::Input(name) = self.items[i].entry else {
                    return;
                };
                let snapped = pos2(at.0 as f32, at.1 as f32);
                let into = st.into;
                match into {
                    Some(t) => {
                        if let Some(owner) = nodes.get(t.node).and_then(|n| n.stmt) {
                            out.wire = Some(Wire::Implicit {
                                name,
                                to: t.node,
                                input: t.input,
                            });
                            out.adopt = Some(Adopt {
                                transient: None,
                                change: crate::instances::Change::Set {
                                    owner,
                                    name: name.into(),
                                    at: crate::instances::offset(snapped, t.corner),
                                },
                            });
                        }
                    }
                    None => {
                        self.add_transient(name, snapped);
                        out.transients = true;
                    }
                }
                self.palette = None;
            }
            palette::Action::Choose(i) => {
                out.add = Some(AddNode {
                    entry: self.items[i].entry,
                    at,
                    from: st.from,
                    expr: None,
                    share: None,
                });
                self.palette = None;
            }
            palette::Action::Quick(q) => {
                out.add = Some(AddNode {
                    entry: palette::Entry::Expr(0),
                    at,
                    from: st.from,
                    expr: Some(q),
                    share: None,
                });
                self.palette = None;
            }
        }
    }

    /// Open the add-node palette with its popup at screen point `p`, adding
    /// at canvas point `at`; opened from output `from`, it lists only the
    /// entries with an input of that port's type (#13, #86).
    fn open_palette(&mut self, nodes: &[Node], p: Pos2, at: Pos2, from: Option<(usize, usize)>) {
        let mut st = palette::State::new(p + vec2(8.0, 8.0), at, from);
        st.from_ty = from.and_then(|(i, k)| nodes.get(i)?.outputs.get(k)?.ty);
        self.palette = Some(st);
        self.lit_type = None;
        self.picker = None;
    }

    /// Open the palette on input `into` of a node (#97), with its popup at
    /// screen point `p`, placing at canvas point `at`: it lists the implicit
    /// values, `uv` first.
    fn open_palette_into(
        &mut self,
        nodes: &[Node],
        corner: Pos2,
        p: Pos2,
        at: Pos2,
        into: (usize, usize),
    ) {
        let mut st = palette::State::new(p + vec2(8.0, 8.0), at, None);
        st.from_ty = nodes.get(into.0).and_then(|n| n.inputs.get(into.1)?.ty);
        st.into = Some(palette::Target {
            node: into.0,
            input: into.1,
            corner,
        });
        self.palette = Some(st);
        self.lit_type = None;
        self.picker = None;
    }

    /// The nodes a node operation acts on, with their top-left corners
    /// (snapped): the selection, if it contains `node` (or `node` is
    /// `None`), else just `node`. Nodes without a statement are left out.
    fn targets(
        &self,
        nodes: &[Node],
        rects: &[Rect],
        node: Option<usize>,
    ) -> Vec<(usize, (i64, i64))> {
        let at = |i: usize| {
            let p = rects[i].min;
            (placement::snap(p.x), placement::snap(p.y))
        };
        let in_sel = |i: usize| self.selection.contains(&key(&nodes[i]));
        let picked: Vec<usize> = match node {
            Some(i) if !in_sel(i) => vec![i],
            _ => (0..nodes.len()).filter(|&i| in_sel(i)).collect(),
        };
        picked
            .into_iter()
            .filter_map(|i| Some((nodes[i].stmt?, at(i))))
            .collect()
    }

    /// Open the inline name editor on node `n` (#17); also on a param just
    /// added from the palette (#47).
    pub fn start_rename(&mut self, n: &Node) {
        if n.stmt.is_some() && n.broken.is_none() {
            self.renaming = Some(Renaming {
                key: key(n),
                buf: n.name.clone(),
                fresh: true,
            });
            self.lit_type = None;
            self.picker = None;
            self.palette = None;
        }
    }

    /// Select every node of a shared `uv` node's group when one of them is
    /// selected (#169): `first` is [`crate::instances::shared`]'s.
    fn join_shared(&mut self, nodes: &[Node], first: &[usize]) {
        if self.selection.is_empty() {
            return;
        }
        let shared = |i: usize| nodes[i].instance.is_some();
        let on: HashSet<usize> = (0..nodes.len())
            .filter(|&i| shared(i) && self.selection.contains(&key(&nodes[i])))
            .map(|i| first[i])
            .collect();
        for i in (0..nodes.len()).filter(|&i| shared(i) && on.contains(&first[i])) {
            self.selection.insert(key(&nodes[i]));
        }
    }

    /// The nodes to select after a paste (#105).
    pub fn select_keys(&mut self, keys: Vec<NodeKey>) {
        self.selection = keys.into_iter().collect();
    }

    /// Ctrl+C, Ctrl+X and Ctrl+V on the canvas (#105): copy or cut the
    /// selected nodes as isoline text, paste text at the cursor (or where the
    /// menu's paste was asked for, else the view's centre). A text field
    /// with the keyboard keeps them (#44).
    fn clip_keys(
        &mut self,
        ui: &mut Ui,
        graph: &Graph,
        rects: &[Rect],
        clip: Rect,
        pointer: Option<Pos2>,
        out: &mut Output,
    ) {
        let menu_paste = self.paste_at.is_some();
        if !menu_paste && (!self.keys || self.wants_keys() || out.op.is_some()) {
            return;
        }
        let typing = ui.ctx().egui_wants_keyboard_input();
        if typing && !menu_paste {
            return;
        }
        let nodes = graph.nodes.as_slice();
        let Some(ev) = ui.input_mut(|i| {
            let k = i.events.iter().position(|e| {
                matches!(
                    e,
                    egui::Event::Copy | egui::Event::Cut | egui::Event::Paste(_)
                )
            })?;
            Some(i.events.remove(k))
        }) else {
            return;
        };
        match ev {
            egui::Event::Paste(text) => {
                let at = self.paste_at.take().unwrap_or_else(|| {
                    let s = pointer
                        .filter(|p| clip.contains(*p))
                        .unwrap_or(clip.center());
                    self.view.to_canvas(clip.min, s)
                });
                out.op = Some(NodeOp::Paste {
                    text,
                    at: (placement::snap(at.x), placement::snap(at.y)),
                });
            }
            ev => {
                let items = self.targets(nodes, rects, None);
                let implicit: Vec<(usize, String)> = (0..nodes.len())
                    .filter(|&i| {
                        let n = &nodes[i];
                        n.instance.is_some() && self.selection.contains(&key(n))
                    })
                    .filter_map(|i| crate::instances::target(graph, i))
                    .collect();
                let cut = matches!(ev, egui::Event::Cut);
                out.op = match (items.is_empty(), cut) {
                    (true, false) => {
                        out.refused = Some("select nodes to copy".into());
                        None
                    }
                    (true, true) if implicit.is_empty() => {
                        out.refused = Some("select nodes to cut".into());
                        None
                    }
                    (_, false) => Some(NodeOp::Copy(items)),
                    (_, true) => Some(NodeOp::Cut { items, implicit }),
                };
            }
        }
    }

    /// Ctrl+A on the canvas selects every node (#167). The code pane, the
    /// command line, a node editor or any text field with the keyboard keeps
    /// it for its own select-all.
    fn select_all_key(&mut self, ui: &mut Ui, nodes: &[Node], out: &mut Output) {
        if !self.keys || self.wants_keys() || out.op.is_some() {
            return;
        }
        let typing = ui.ctx().egui_wants_keyboard_input()
            || ui.ctx().memory(|m| {
                m.focused().is_some_and(|f| {
                    f == Id::unique("isoline-code") || f == Id::unique("isoline-cmdline")
                })
            });
        if typing || !ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::A)) {
            return;
        }
        self.wire_sel = None;
        self.selection = nodes.iter().map(key).collect();
    }

    /// F2 renames, Ctrl+D duplicates and Del deletes the selected nodes (or
    /// the node of the statement under the code cursor) (#17).
    fn node_keys(
        &mut self,
        ui: &mut Ui,
        graph: &Graph,
        rects: &[Rect],
        selected: Option<usize>,
        out: &mut Output,
    ) {
        let nodes = graph.nodes.as_slice();
        if !self.keys || self.wants_keys() || out.op.is_some() {
            return;
        }
        let typing = ui.ctx().memory(|m| {
            m.focused().is_some_and(|f| {
                f == Id::unique("isoline-code") || f == Id::unique("isoline-cmdline")
            })
        });
        if typing {
            return;
        }
        // A selected wire (#56): Del or Backspace removes it.
        if let Some(w) = self.wire_sel.as_ref().and_then(|k| find_wire(graph, k)) {
            let del = ui.input_mut(|i| {
                i.consume_key(Modifiers::NONE, Key::Delete)
                    || i.consume_key(Modifiers::NONE, Key::Backspace)
            });
            if del {
                out.wire = Some(remove_wire(nodes, &graph.edges[w]));
                self.wire_sel = None;
            }
            return;
        }
        let mut group = self.targets(nodes, rects, None);
        // Only `uv` nodes selected (#94): the keys act on them, not on the
        // node under the code cursor.
        if group.is_empty() && self.implicit_keys(ui, graph, rects, out) {
            return;
        }
        if group.is_empty()
            && let Some(i) = nodes
                .iter()
                .position(|n| n.stmt.is_some() && n.stmt == selected)
        {
            group = self.targets(nodes, rects, Some(i));
        }
        if group.is_empty() {
            return;
        }
        let (f2, dup, del) = ui.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::F2),
                i.consume_key(Modifiers::COMMAND, Key::D),
                i.consume_key(Modifiers::NONE, Key::Delete),
            )
        });
        if f2 {
            if let [(s, _)] = group.as_slice()
                && let Some(n) = nodes.iter().find(|n| n.stmt == Some(*s))
            {
                self.start_rename(n);
            } else {
                out.refused = Some("select one node to rename".into());
            }
        } else if dup {
            out.op = Some(NodeOp::Duplicate(group));
        } else if del {
            out.op = Some(NodeOp::Delete(group.into_iter().map(|g| g.0).collect()));
        }
    }

    /// Ctrl+D and Del on selected implicit-value nodes (#94, #108): a
    /// duplicate is a transient node below each; deleting one disconnects
    /// it from its consumer. Whether any such node is selected (the keys are
    /// theirs then).
    fn implicit_keys(
        &mut self,
        ui: &mut Ui,
        graph: &Graph,
        rects: &[Rect],
        out: &mut Output,
    ) -> bool {
        let nodes = graph.nodes.as_slice();
        let picked: Vec<usize> = (0..nodes.len())
            .filter(|&i| {
                let n = &nodes[i];
                n.kind.is_none() && n.broken.is_none() && self.selection.contains(&key(n))
            })
            .collect();
        if picked.is_empty() {
            return false;
        }
        let (dup, del) = ui.input_mut(|i| {
            (
                i.consume_key(Modifiers::COMMAND, Key::D),
                i.consume_key(Modifiers::NONE, Key::Delete),
            )
        });
        if dup {
            // One copy of a shared node (#169).
            let first = crate::instances::shared(nodes, rects);
            for &i in picked.iter().filter(|&&i| first[i] == i) {
                let at = rects[i].min + vec2(0.0, crate::instances::DUPLICATE_STEP);
                self.add_transient(&nodes[i].name, at);
            }
            out.transients = true;
        } else if del {
            for &i in &picked {
                match nodes[i].transient {
                    // Transient nodes (#97) are the canvas's own.
                    Some(id) => {
                        self.remove_transient(id);
                        out.transients = true;
                    }
                    None => out
                        .delete_implicit
                        .extend(crate::instances::target(graph, i)),
                }
            }
        }
        true
    }

    /// Open the colour picker or doc editor on a node, closing the other
    /// inline editors.
    fn open_attr(&mut self, e: AttrEdit) {
        self.attr_edit = Some(e);
        self.renaming = None;
        self.lit_type = None;
        self.picker = None;
        self.palette = None;
    }

    /// The colour picker or doc editor opened from the node menu (#40),
    /// under the node. A pick sets `#[color]` (a drag is coalesced by the
    /// app); the doc editor sets `#[doc]` on Enter or when it loses the
    /// keyboard (blank removes it), and closes unchanged on Esc (#168).
    fn attr_ui(
        &mut self,
        ui: &mut Ui,
        nodes: &[Node],
        screen: &[Rect],
        font: &FontId,
        out: &mut Output,
    ) {
        let Some(edit) = self.attr_edit.as_mut() else {
            return;
        };
        let k = match edit {
            AttrEdit::Color { key, .. }
            | AttrEdit::Doc { key, .. }
            | AttrEdit::Size { key, .. } => key.clone(),
        };
        let Some(i) = nodes.iter().position(|n| key(n) == k) else {
            self.attr_edit = None;
            return;
        };
        let (n, r) = (&nodes[i], screen[i]);
        let Some(stmt) = n.stmt else {
            self.attr_edit = None;
            return;
        };
        // Under the node's subtitle.
        let at = r.left_bottom() + vec2(0.0, 20.0 * self.view.zoom);
        match edit {
            AttrEdit::Color { rgba, fresh, .. } => {
                let was = *rgba;
                let pop = crate::colorpick::popup(
                    ui.ctx(),
                    at,
                    &format!("{} · colour", n.name),
                    rgba,
                    false,
                    &self.colours,
                    std::mem::take(fresh),
                );
                if pop.changed && *rgba != was {
                    let hex = crate::colorpick::hex_text(*rgba, false);
                    out.attr = Some(AttrChange::Color {
                        stmt,
                        hex: Some(hex),
                    });
                }
                if pop.close {
                    self.attr_edit = None;
                }
            }
            AttrEdit::Doc { buf, fresh, .. } => {
                let w = r.width().max(320.0);
                let field = Rect::from_min_size(at, vec2(w, theme::FONT_SIZE + 10.0));
                let resp = egui::Area::new(Id::unique("isoline-doc-edit-area"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(field.min)
                    .show(ui.ctx(), |ui| {
                        // The frame is drawn in the field's own layer, under
                        // its text.
                        ui.painter().rect(
                            field.expand(3.0),
                            CornerRadius::ZERO,
                            PANEL,
                            Stroke::new(1.0, ACCENT),
                            StrokeKind::Outside,
                        );
                        ui.add_sized(
                            field.size(),
                            egui::TextEdit::singleline(buf)
                                .font(font.clone())
                                .hint_text("doc · Enter sets, Esc cancels")
                                .frame(egui::Frame::NONE)
                                .margin(vec2(4.0, 2.0)),
                        )
                    })
                    .inner;
                if std::mem::take(fresh) {
                    resp.request_focus();
                    return;
                }
                match field_end(ui, &resp) {
                    FieldEnd::Open => {}
                    FieldEnd::Cancel => self.attr_edit = None,
                    FieldEnd::Commit => {
                        if buf.trim() != n.doc.as_deref().unwrap_or("").trim() {
                            out.attr = Some(AttrChange::Doc {
                                stmt,
                                text: buf.trim().to_string(),
                            });
                        }
                        self.attr_edit = None;
                    }
                }
            }
            // Drawn by `size_ui`.
            AttrEdit::Size { .. } => {}
        }
    }

    /// An `out`'s size editor (#215): `auto` and the presets set it at a
    /// click; the field takes `N` or `WxH` (empty is `auto`) on Enter. Esc
    /// or a press outside closes it unchanged.
    fn size_ui(&mut self, ui: &mut Ui, nodes: &[Node], screen: &[Rect], out: &mut Output) {
        let Some(AttrEdit::Size { key: k, buf, fresh }) = self.attr_edit.as_mut() else {
            return;
        };
        let Some(i) = nodes.iter().position(|n| key(n) == *k) else {
            self.attr_edit = None;
            return;
        };
        let (n, r) = (&nodes[i], screen[i]);
        let (Some(stmt), Some(o)) = (n.stmt, &n.out) else {
            self.attr_edit = None;
            return;
        };
        let now = o.size;
        let at = r.left_bottom() + vec2(0.0, 20.0 * self.view.zoom);
        let mut pick: Option<Option<(u32, u32)>> = None;
        let shown = egui::Area::new(Id::unique("isoline-size-edit-area"))
            .order(egui::Order::Foreground)
            .fixed_pos(at)
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.colored_label(DIM, format!("{} · export size", n.name));
                    });
                    ui.horizontal(|ui| {
                        if ui.selectable_label(now.is_none(), "auto").clicked() {
                            pick = Some(None);
                        }
                        for p in SIZE_PRESETS {
                            if ui
                                .selectable_label(now == Some((p, p)), p.to_string())
                                .clicked()
                            {
                                pick = Some(Some((p, p)));
                            }
                        }
                    });
                    ui.add(
                        egui::TextEdit::singleline(buf)
                            .hint_text("N or WxH · Enter sets, Esc cancels")
                            .desired_width(240.0),
                    )
                })
            });
        let field = shown.inner.inner;
        if std::mem::take(fresh) {
            field.request_focus();
            return;
        }
        let (enter, esc, pressed) = ui.input(|i| {
            (
                i.key_pressed(Key::Enter),
                i.key_pressed(Key::Escape),
                i.pointer
                    .any_pressed()
                    .then(|| i.pointer.interact_pos())
                    .flatten(),
            )
        });
        let want = if let Some(p) = pick {
            Some(p)
        } else if enter {
            match buf.trim() {
                "" => Some(None),
                t => isoline_io::manifest::parse_size(t).ok().map(Some),
            }
        } else {
            None
        };
        if let Some(size) = want {
            if size != now {
                out.op = Some(NodeOp::Size { stmt, size });
            }
            self.attr_edit = None;
        } else if esc || pressed.is_some_and(|p| !shown.response.rect.contains(p)) {
            self.attr_edit = None;
        }
    }

    /// The inline name editor over a node's header (#17): Enter or clicking
    /// elsewhere renames, Esc cancels (#168).
    fn rename_ui(
        &mut self,
        ui: &mut Ui,
        nodes: &[Node],
        screen: &[Rect],
        font: &FontId,
        out: &mut Output,
    ) {
        let Some(rn) = self.renaming.as_mut() else {
            return;
        };
        let Some(i) = nodes.iter().position(|n| key(n) == rn.key) else {
            self.renaming = None;
            return;
        };
        let row_h = ui.fonts_mut(|f| f.row_height(font));
        let (field, margin) = rename_field(screen[i], title_band(&nodes[i]), self.view.zoom, row_h);
        let resp = ui.put(
            field,
            egui::TextEdit::singleline(&mut rn.buf)
                .font(font.clone())
                .margin(margin),
        );
        if std::mem::take(&mut rn.fresh) {
            resp.request_focus();
            if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), resp.id) {
                let all = egui::text::CCursorRange::two(
                    egui::text::CCursor::new(0),
                    egui::text::CCursor::new(rn.buf.chars().count()),
                );
                state.cursor.set_char_range(Some(all));
                state.store(ui.ctx(), resp.id);
            }
            return;
        }
        match field_end(ui, &resp) {
            FieldEnd::Open => {}
            FieldEnd::Cancel => self.renaming = None,
            // Checked by the rename itself: a bad or builtin name is
            // reported and the old one kept (#168).
            FieldEnd::Commit => {
                let to = rn.buf.trim().to_string();
                if let Some(stmt) = nodes[i].stmt
                    && to != nodes[i].name
                {
                    out.op = Some(NodeOp::Rename { stmt, to });
                }
                self.renaming = None;
            }
        }
    }

    /// node, widget slot ([`swatch_slot`]) and screen rectangle (#12, #50).
    /// node, input and screen rectangle (#12).
    #[allow(clippy::too_many_arguments)]
    fn literal_widgets(
        &mut self,
        ui: &mut Ui,
        painter: &Painter,
        clip: Rect,
        nodes: &[Node],
        list: &[(usize, usize, Rect)],
        font: &FontId,
        out: &mut Output,
    ) {
        let radius = CornerRadius::same(3);
        let mut picker_at: Option<(usize, usize, Lit, Pos2)> = None;
        let mut choice_at: Option<(usize, usize, Rect)> = None;
        let mut typing_seen = false;
        // Tab / Shift+Tab out of a typed field: from (node, slot, part), back.
        let mut tab_from: Option<(Field, bool)> = None;
        let ch = font.size * 0.6;
        let mut path_seen = false;
        for &(i, k, wr) in list {
            let n = &nodes[i];
            if let Some(p) = n.inputs.get(k).filter(|p| p.path.is_some()) {
                // A path row (#99): the file name, typed after a click, and
                // `…` for the file dialog.
                let Some(cur) = p.path_value() else {
                    continue;
                };
                let vis = wr.intersect(clip);
                if !vis.is_positive() {
                    continue;
                }
                let nk = key(n);
                let typing = self
                    .path_type
                    .as_ref()
                    .is_some_and(|t| t.key == nk && t.input == k);
                // Edited only while the window has focus (#119): away (say,
                // dragging a file from Explorer) it shows as at rest, with
                // no caret, and takes focus back on return.
                let window_focused = ui.input(|i| i.focused);
                if typing && !window_focused {
                    path_seen = true;
                    if let Some(ty) = self.path_type.as_mut() {
                        ty.fresh = true;
                    }
                }
                if typing && window_focused {
                    path_seen = true;
                    let ty = self.path_type.as_mut().expect("typing");
                    let field_id = Id::unique(("isoline-path-field", &nk.name, nk.kind, k));
                    let w = wr.width().max(32.0 * ch);
                    let field =
                        Rect::from_min_size(wr.min, vec2(w, wr.height())).expand2(vec2(2.0, 2.0));
                    let r = ui.put(
                        field,
                        egui::TextEdit::singleline(&mut ty.buf)
                            .id(field_id)
                            .font(font.clone())
                            .margin(vec2(2.0, 0.0)),
                    );
                    if std::mem::take(&mut ty.fresh) {
                        r.request_focus();
                        continue;
                    }
                    let (enter, esc) =
                        ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape)));
                    if esc {
                        self.path_type = None;
                    } else if enter || !r.has_focus() {
                        let b = ty.buf.trim().to_string();
                        if b != cur {
                            out.literal = Some(LitChange {
                                node: i,
                                input: k,
                                text: isoline_lang::paths::literal(&b),
                            });
                        }
                        self.path_type = None;
                    }
                    continue;
                }
                let bw = (2.0 * ch + 4.0).min(wr.width() * 0.4);
                let name_r = Rect::from_min_max(wr.min, pos2(wr.max.x - bw, wr.max.y));
                let btn_r = Rect::from_min_max(pos2(wr.max.x - bw, wr.min.y), wr.max);
                let id = Id::unique(("isoline-path", &nk.name, nk.kind, k));
                let resp = ui.interact(name_r.intersect(clip), id, Sense::click());
                let bresp = ui.interact(btn_r.intersect(clip), id.with("browse"), Sense::click());
                let border = |hot: bool| {
                    Stroke::new(
                        1.0,
                        if p.missing {
                            ERROR
                        } else if hot {
                            ACCENT
                        } else {
                            NODE_BORDER
                        },
                    )
                };
                painter.rect(
                    name_r,
                    radius,
                    WIDGET_FILL,
                    border(resp.hovered()),
                    StrokeKind::Inside,
                );
                painter.rect(
                    btn_r,
                    radius,
                    WIDGET_FILL,
                    border(bresp.hovered()),
                    StrokeKind::Inside,
                );
                // The end of the path, the file name, cut at its start.
                let shown = match self.path_type.as_ref().filter(|_| typing) {
                    Some(ty) => ty.buf.clone(),
                    None => cur.clone(),
                };
                let fits = (name_r.width() / ch).floor() as usize;
                painter.text(
                    name_r.left_center() + vec2(4.0, 0.0),
                    Align2::LEFT_CENTER,
                    cut_start(file_name(&shown), fits.saturating_sub(1).max(1)),
                    font.clone(),
                    if p.missing { ERROR } else { TEXT },
                );
                painter.text(
                    btn_r.center(),
                    Align2::CENTER_CENTER,
                    "…",
                    font.clone(),
                    if bresp.hovered() { ACCENT } else { DIM },
                );
                if resp.hovered() || bresp.hovered() {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                }
                let tip = if p.missing {
                    format!("{cur}\ncan't be read")
                } else {
                    cur.clone()
                };
                let resp = resp.on_hover_text(tip);
                let bresp = bresp.on_hover_text("choose a file…");
                if resp.clicked() {
                    path_seen = true;
                    self.path_type = Some(PathType {
                        key: nk.clone(),
                        input: k,
                        buf: cur.clone(),
                        fresh: true,
                    });
                }
                if bresp.clicked() {
                    out.path_pick = Some((i, k));
                }
                // Its own right-click menu: the row takes the click.
                let dir = self.graph_dir.clone();
                for r in [&resp, &bresp] {
                    r.context_menu(|ui| path_menu(ui, &cur, (i, k), dir.as_deref(), out));
                }
                continue;
            }
            // An omitted argument shows its default, dimmed (#85).
            let default = n
                .inputs
                .get(k)
                .is_some_and(|p| matches!(p.binding, Binding::Default(_)));
            if let Some(cur) = n.inputs.get(k).and_then(widget_choice) {
                // An enum argument: a dropdown of its choices (#85).
                let vis = wr.intersect(clip);
                if !vis.is_positive() {
                    continue;
                }
                let nk = key(n);
                let id = Id::unique(("isoline-choice", &nk.name, nk.kind, k));
                let resp = ui.interact(vis, id, Sense::click());
                let open = self
                    .choosing
                    .as_ref()
                    .is_some_and(|c| c.key == nk && c.input == k);
                let hot = open || resp.hovered();
                if resp.hovered() {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                }
                painter.rect(
                    wr,
                    radius,
                    WIDGET_FILL,
                    Stroke::new(1.0, if hot { ACCENT } else { NODE_BORDER }),
                    StrokeKind::Inside,
                );
                let fits = (wr.width() / (font.size * 0.6)).floor() as usize;
                painter.text(
                    wr.left_center() + vec2(4.0, 0.0),
                    Align2::LEFT_CENTER,
                    cut(cur, fits.saturating_sub(2).max(1)),
                    font.clone(),
                    if default { DIM } else { TEXT },
                );
                painter.text(
                    wr.right_center() - vec2(3.0, 0.0),
                    Align2::RIGHT_CENTER,
                    "▾",
                    font.clone(),
                    DIM,
                );
                if resp.clicked() {
                    self.choosing = (!open).then(|| Choosing {
                        key: nk.clone(),
                        input: k,
                        fresh: true,
                    });
                }
                if self
                    .choosing
                    .as_ref()
                    .is_some_and(|c| c.key == nk && c.input == k)
                {
                    choice_at = Some((i, k, wr));
                }
                continue;
            }
            let Some((whole, lit)) = slot_lit(n, k) else {
                continue;
            };
            let nk = key(n);
            // A number or a colour is one field; a vector, one number field
            // per component (#173), each scrubbed and typed on its own.
            let parts = fields(n, k);
            let rects = match lit {
                Lit::Vec(c, _) => component_rects(wr, c, (ch * 0.35).max(1.0)),
                _ => vec![wr],
            };
            for (part, fr) in parts.into_iter().zip(rects) {
                let Some((t, lit)) = field_lit(n, k, part) else {
                    continue;
                };
                let t = &t;
                let vis = fr.intersect(clip);
                if !vis.is_positive() {
                    continue;
                }
                let mine = |key: &NodeKey, input: usize, p: Option<usize>| {
                    *key == nk && input == k && p == part
                };
                // A component's value goes back into its vector, only that
                // component's text rewritten (#173).
                let change = |text: String| {
                    let text = match part {
                        Some(j) => widgets::with_component(&whole, j, &text)?,
                        None => text,
                    };
                    Some(LitChange {
                        node: i,
                        input: k,
                        text,
                    })
                };
                // Typing a value (#86): after a click, or reached with Tab.
                // Only while the window has focus (#119); away, the value
                // shows as at rest and the field takes focus back on return.
                let window_focused = ui.input(|i| i.focused);
                if !window_focused
                    && let Some(ty) = self
                        .lit_type
                        .as_mut()
                        .filter(|s| mine(&s.key, s.input, s.part))
                {
                    typing_seen = true;
                    ty.fresh = true;
                }
                if let Some(ty) = self
                    .lit_type
                    .as_mut()
                    .filter(|s| window_focused && mine(&s.key, s.input, s.part))
                {
                    typing_seen = true;
                    let field_id = Id::unique(("isoline-lit-field", &nk.name, nk.kind, k, part));
                    // Tab moves on and ↑ / ↓ nudge: the field must not see them.
                    let focused = ui.memory(|m| m.has_focus(field_id));
                    let (tab, steps, scale) = if focused {
                        ui.input_mut(|i| {
                            let back = i.consume_key(Modifiers::SHIFT, Key::Tab);
                            let fwd = i.consume_key(Modifiers::NONE, Key::Tab);
                            let m = i.modifiers;
                            let up = i.consume_key(m, Key::ArrowUp);
                            let down = i.consume_key(m, Key::ArrowDown);
                            let tab = (back || fwd).then_some(back);
                            let steps = f64::from(i8::from(up) - i8::from(down));
                            (tab, steps, widgets::nudge_scale(m.shift, m.command))
                        })
                    } else {
                        (None, 0.0, 1.0)
                    };
                    if steps != 0.0
                        && let Some(text) = widgets::checked(&ty.buf, ty.like)
                            .ok()
                            .and_then(|s| widgets::parse(&s, None))
                            .and_then(|l| widgets::nudged(l, steps, scale))
                    {
                        ty.buf = text.clone();
                        if text != *t {
                            out.literal = change(text).or(out.literal.take());
                        }
                    }
                    let valid = widgets::checked(&ty.buf, ty.like);
                    let w = fr.width().max(NUMBER_CHARS * ch);
                    let field = Rect::from_center_size(fr.center(), vec2(w, fr.height()))
                        .expand2(vec2(8.0, 2.0));
                    let r = ui.put(
                        field,
                        egui::TextEdit::singleline(&mut ty.buf)
                            .id(field_id)
                            .font(font.clone())
                            .text_color(if valid.is_ok() { TEXT } else { ERROR })
                            .align(Align2::CENTER_CENTER)
                            .margin(vec2(2.0, 0.0)),
                    );
                    if std::mem::take(&mut ty.fresh) {
                        r.request_focus();
                        if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), r.id) {
                            let all = egui::text::CCursorRange::two(
                                egui::text::CCursor::new(0),
                                egui::text::CCursor::new(ty.buf.chars().count()),
                            );
                            state.cursor.set_char_range(Some(all));
                            state.store(ui.ctx(), r.id);
                        }
                        continue;
                    }
                    // An invalid value is shown under the field, not committed.
                    if let Err(e) = &valid {
                        let g = painter.layout_no_wrap(e.clone(), font.clone(), ERROR);
                        let at = field.left_bottom() + vec2(0.0, 3.0);
                        let bg = Rect::from_min_size(at, g.size()).expand(3.0);
                        painter.rect_filled(bg, radius, PANEL);
                        painter.rect_stroke(
                            bg,
                            radius,
                            Stroke::new(1.0, ERROR),
                            StrokeKind::Inside,
                        );
                        painter.galley(at, g, ERROR);
                    }
                    let (enter, esc) =
                        ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape)));
                    if esc {
                        self.lit_type = None;
                    } else if enter || tab.is_some() {
                        match valid {
                            Ok(text) => {
                                if text != *t {
                                    out.literal = change(text).or(out.literal.take());
                                }
                                self.lit_type = None;
                                tab_from = tab.map(|back| ((i, k, part), back));
                            }
                            // Stay, so the value can be fixed.
                            Err(_) => r.request_focus(),
                        }
                    } else if !r.has_focus() {
                        // Clicked away: a valid value is kept, else dropped.
                        if let Ok(text) = valid
                            && text != *t
                        {
                            out.literal = change(text).or(out.literal.take());
                        }
                        self.lit_type = None;
                    }
                    continue;
                }
                let id = Id::unique(("isoline-lit", &nk.name, nk.kind, k, part));
                match lit {
                    Lit::Color(h) => {
                        let resp = ui.interact(vis, id, Sense::click());
                        let open = self
                            .picker
                            .as_ref()
                            .is_some_and(|s| mine(&s.key, s.input, None));
                        let stroke = if open || resp.hovered() {
                            Stroke::new(1.5, ACCENT)
                        } else {
                            Stroke::new(1.0, NODE_BORDER)
                        };
                        let fill = rgba_color(h.rgba);
                        let fill = if default {
                            fill.gamma_multiply(0.5)
                        } else {
                            fill
                        };
                        painter.rect(fr, radius, fill, stroke, StrokeKind::Inside);
                        if resp.hovered() {
                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                        }
                        if resp.clicked() {
                            self.picker = (!open).then(|| Picker {
                                key: nk.clone(),
                                input: k,
                                fresh: true,
                            });
                        }
                        if self
                            .picker
                            .as_ref()
                            .is_some_and(|s| mine(&s.key, s.input, None))
                        {
                            picker_at = Some((i, k, lit, fr.left_bottom()));
                        }
                    }
                    Lit::Int(_) | Lit::Float(_) | Lit::Vec(..) => {
                        let resp = ui.interact(vis, id, Sense::click_and_drag());
                        let (pos, down, origin, fine) = ui.input(|i| {
                            (
                                i.pointer.interact_pos(),
                                i.pointer.primary_down(),
                                i.pointer.press_origin(),
                                i.modifiers.shift,
                            )
                        });
                        let pressed_here = self
                            .lit_press
                            .as_ref()
                            .is_some_and(|d| mine(&d.key, d.input, d.part));
                        if resp.is_pointer_button_down_on()
                            && !pressed_here
                            && let Some(o) = origin
                        {
                            self.lit_press = Some(LitPress {
                                key: nk.clone(),
                                input: k,
                                part,
                                start: lit,
                                press: widgets::Press::new(o),
                            });
                        }
                        let mut dragging = false;
                        let mut types = false;
                        if let Some(d) = self
                            .lit_press
                            .as_mut()
                            .filter(|d| mine(&d.key, d.input, d.part))
                        {
                            if down {
                                if let Some(p) = pos
                                    && d.press.moved(p)
                                {
                                    dragging = true;
                                    // From the value at the press, so every
                                    // frame writes the same text for the
                                    // same pointer (#171).
                                    if let Some(text) =
                                        widgets::dragged(d.start, d.press.dx(p), fine)
                                        && text != *t
                                    {
                                        out.literal = change(text).or(out.literal.take());
                                    }
                                }
                            } else {
                                // Released: in place it was a click, which types.
                                types = !d.press.is_drag();
                                self.lit_press = None;
                            }
                        } else {
                            // A press and release within one frame never
                            // shows the button down: egui's click stands in.
                            types = resp.clicked();
                        }
                        if types {
                            // Typing starts now: not a widget that went away.
                            typing_seen = true;
                            self.picker = None;
                            self.lit_type = Some(LitType {
                                key: nk.clone(),
                                input: k,
                                part,
                                buf: t.clone(),
                                like: lit,
                                fresh: true,
                            });
                        }
                        let hot = resp.hovered() || dragging;
                        if hot {
                            ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                        }
                        painter.rect(
                            fr,
                            radius,
                            WIDGET_FILL,
                            Stroke::new(1.0, if hot { ACCENT } else { NODE_BORDER }),
                            StrokeKind::Inside,
                        );
                        let fits = (fr.width() / ch).floor() as usize;
                        // A constant expression (`tau / 4`) shows its value;
                        // hovering shows the expression (#177).
                        let constant = widgets::constant(t);
                        let shown = constant.map_or_else(|| t.clone(), constant_text);
                        painter.text(
                            fr.center(),
                            Align2::CENTER_CENTER,
                            cut(&shown, fits.max(1)),
                            font.clone(),
                            if dragging {
                                ACCENT
                            } else if default {
                                DIM
                            } else {
                                TEXT
                            },
                        );
                        // The scrub arrows, where the field has room.
                        if hot && fits > shown.chars().count() + 1 {
                            let arrow = |at: Pos2, a: Align2, s: &str| {
                                painter.text(at, a, s, font.clone(), DIM);
                            };
                            arrow(fr.left_center() + vec2(2.0, 0.0), Align2::LEFT_CENTER, "‹");
                            arrow(
                                fr.right_center() - vec2(2.0, 0.0),
                                Align2::RIGHT_CENTER,
                                "›",
                            );
                        }
                        if let (Some(j), true) = (part, resp.hovered()) {
                            let axis = ["x", "y", "z", "w"][j.min(3)];
                            let p = n.inputs.get(k).map_or("", |p| p.name.as_str());
                            resp.on_hover_text(format!("{}.{p}.{axis}", n.name));
                        } else if constant.is_some() && resp.hovered() {
                            resp.on_hover_text(format!("{t} = {}", shown));
                        }
                    }
                }
            }
        }
        if !typing_seen {
            // The widget scrolled away, zoomed out or lost its literal.
            self.lit_type = None;
        }
        if !path_seen {
            self.path_type = None;
        }
        // Tab: type into the next (Shift: previous) widget on screen, in
        // node order, then slot order, then a vector's components (#86,
        // #173); enum dropdowns are skipped (#85).
        if let Some((cur, back)) = tab_from {
            let mut order: Vec<Field> = list
                .iter()
                .filter(|(_, _, wr)| wr.intersect(clip).is_positive())
                .filter(|&&(i, k, _)| slot_lit(&nodes[i], k).is_some())
                .flat_map(|&(i, k, _)| fields(&nodes[i], k).into_iter().map(move |p| (i, k, p)))
                .collect();
            order.sort_unstable();
            order.dedup();
            if let Some((i, k, part)) = widgets::tab_target(&order, cur, back)
                && let Some((t, like)) = field_lit(&nodes[i], k, part)
            {
                self.picker = None;
                self.lit_type = Some(LitType {
                    key: key(&nodes[i]),
                    input: k,
                    part,
                    buf: t,
                    like,
                    fresh: true,
                });
            }
        }
        self.choice_ui(ui, nodes, choice_at, font, out);
        // The colour picker, under its swatch.
        let Some((i, k, Lit::Color(_), at)) = picker_at else {
            self.picker = None;
            return;
        };
        let Some((_, Lit::Color(h))) = slot_lit(&nodes[i], k) else {
            self.picker = None;
            return;
        };
        let mut rgba = h.rgba;
        let n = &nodes[i];
        let title = match n.inputs.get(k) {
            Some(p) => format!("{}.{}", n.name, p.name),
            None => format!("{} · colour {}", n.name, k - n.inputs.len() + 1),
        };
        let fresh = self
            .picker
            .as_mut()
            .is_some_and(|p| std::mem::take(&mut p.fresh));
        let pop = crate::colorpick::popup(
            ui.ctx(),
            at + vec2(0.0, 4.0),
            &title,
            &mut rgba,
            h.alpha(),
            &self.colours,
            fresh,
        );
        if pop.changed && rgba != h.rgba {
            out.literal = Some(LitChange {
                node: i,
                input: k,
                text: h.write(rgba),
            });
        }
        if pop.close {
            self.picker = None;
        }
    }

    /// The open dropdown of an enum argument (#85), under its widget `wr`:
    /// picking a choice sets the argument; a click elsewhere or Esc closes
    /// it.
    fn choice_ui(
        &mut self,
        ui: &Ui,
        nodes: &[Node],
        at: Option<(usize, usize, Rect)>,
        font: &FontId,
        out: &mut Output,
    ) {
        let Some((i, k, wr)) = at else {
            self.choosing = None;
            return;
        };
        let Some(p) = nodes[i].inputs.get(k) else {
            self.choosing = None;
            return;
        };
        let cur = widget_choice(p).unwrap_or("");
        let fresh = self
            .choosing
            .as_mut()
            .is_some_and(|c| std::mem::take(&mut c.fresh));
        let area = egui::Area::new(Id::unique("isoline-choice-list"))
            .order(egui::Order::Foreground)
            .fixed_pos(wr.left_bottom() + vec2(0.0, 2.0))
            .show(ui.ctx(), |ui| {
                egui::Frame::NONE
                    .fill(PANEL)
                    .stroke(Stroke::new(1.0, ACCENT))
                    .inner_margin(theme::margin2(theme::GAP_S, theme::GAP_XS))
                    .show(ui, |ui| {
                        ui.set_min_width(wr.width());
                        // Full-width rows, so the hover fill is the row (#163).
                        let rows = egui::Layout::top_down_justified(egui::Align::Min);
                        ui.with_layout(rows, |ui| {
                            let mut picked = None;
                            for &o in p.options {
                                let text = egui::RichText::new(o)
                                    .font(font.clone())
                                    .color(if o == cur { ACCENT } else { TEXT });
                                if ui.selectable_label(o == cur, text).clicked() {
                                    picked = Some(o);
                                }
                            }
                            picked
                        })
                        .inner
                    })
                    .inner
            });
        if let Some(o) = area.inner {
            if o != cur {
                out.literal = Some(LitChange {
                    node: i,
                    input: k,
                    text: o.to_string(),
                });
            }
            self.choosing = None;
            return;
        }
        let clicked_out = ui.input(|i| i.pointer.any_click())
            && !area.response.hovered()
            && !ui.rect_contains_pointer(wr);
        if !fresh && (clicked_out || ui.input(|i| i.key_pressed(Key::Escape))) {
            self.choosing = None;
        }
    }

    /// A finished move of `keys` by `delta`: snap each node to the grid. A
    /// transient `uv` node keeps the new place for the session; an instance
    /// (#94) gets a new offset from its owner, and one whose owner moved
    /// without it gets the offset that keeps it where it is (#170); the
    /// rest are returned for the app to write as `#[pos]`, unless they did
    /// not move. The owner of a moved instance is pinned where it is, so
    /// auto-layout never carries a placed `uv` node away.
    fn release_move(
        &mut self,
        graph: &Graph,
        base: &[Rect],
        keys: &[NodeKey],
        delta: Vec2,
    ) -> (Vec<(NodeKey, i64, i64)>, Vec<crate::instances::Change>) {
        let nodes = graph.nodes.as_slice();
        let snap = |p: Pos2| pos2(placement::snap(p.x) as f32, placement::snap(p.y) as f32);
        let moving = |i: usize| keys.contains(&key(&nodes[i]));
        // Unpinned owners of moved instances, pinned where they stand.
        let pin: HashSet<usize> = nodes
            .iter()
            .enumerate()
            .filter(|&(i, _)| moving(i))
            .filter_map(|(_, n)| n.instance.as_ref().map(|o| o.owner))
            .filter(|&o| {
                o < nodes.len()
                    && nodes[o].stmt.is_some()
                    && !moving(o)
                    && !self.pins.contains_key(&key(&nodes[o]))
            })
            .collect();
        // Where a node's corner ends up: snapped when it moved.
        let end = |i: usize| {
            if moving(i) {
                snap(base[i].min + delta)
            } else if pin.contains(&i) {
                snap(base[i].min)
            } else {
                base[i].min
            }
        };
        let mut place = Vec::new();
        let mut inst = Vec::new();
        for (i, n) in nodes.iter().enumerate() {
            let k = key(n);
            if let Some(o) = &n.instance {
                if moving(i) {
                    inst.extend(crate::instances::moved(graph, i, end(i), end(o.owner)));
                } else if o.owner < nodes.len() && end(o.owner) != base[o.owner].min {
                    inst.extend(crate::instances::moved(graph, i, base[i].min, end(o.owner)));
                }
                continue;
            }
            if !moving(i) && !pin.contains(&i) {
                continue;
            }
            let snapped = end(i);
            if n.stmt.is_none() {
                self.positions.insert(k, snapped);
            } else if snapped != base[i].min || pin.contains(&i) {
                place.push((k, snapped.x as i64, snapped.y as i64));
            }
        }
        (place, inst)
    }

    fn draw_grid(&self, painter: &Painter, rect: Rect) {
        let (step, alpha) = grid_step(self.view.zoom);
        let color = CANVAS_DOT.gamma_multiply(alpha);
        let dot = (1.5 * self.view.zoom).clamp(1.0, 2.0);
        let lo = self.view.to_canvas(rect.min, rect.min);
        let hi = self.view.to_canvas(rect.min, rect.max);
        let mut mesh = Mesh::default();
        let mut y = (lo.y / step).floor() * step;
        while y <= hi.y {
            let mut x = (lo.x / step).floor() * step;
            while x <= hi.x {
                let s = self.view.to_screen(rect.min, pos2(x, y));
                mesh.add_colored_rect(Rect::from_center_size(s, Vec2::splat(dot)), color);
                x += step;
            }
            y += step;
        }
        painter.add(Shape::mesh(mesh));
    }
}

/// A hover tip at pointer `p`, on a tooltip layer above the node content and
/// the literal widgets; long text wraps, and the tip stays on screen.
fn draw_tip(ui: &Ui, p: Pos2, tip: String, layer: &str) {
    // A fresh layer painter: the canvas painter's clip would cut the tip
    // off at the canvas edge.
    let painter = ui
        .ctx()
        .layer_painter(LayerId::new(egui::Order::Tooltip, Id::unique(layer)));
    let galley = painter.layout(tip, theme::mono(), TEXT, TIP_WIDTH);
    // The popup padding, as egui's own tooltips have (#156).
    let pad = vec2(theme::PAD_POPUP, theme::PAD_POPUP);
    let size = galley.size() + pad * 2.0;
    let screen = ui.ctx().content_rect();
    let mut at = p + vec2(14.0, 14.0);
    if at.x + size.x > screen.right() {
        at.x = (screen.right() - size.x).max(screen.left());
    }
    if at.y + size.y > screen.bottom() {
        at.y = (p.y - 8.0 - size.y).max(screen.top());
    }
    let r = Rect::from_min_size(at, size);
    painter.rect(
        r,
        CornerRadius::ZERO,
        PANEL,
        Stroke::new(1.0, theme::BORDER),
        StrokeKind::Inside,
    );
    painter.galley(at + pad, galley, TEXT);
}

/// Widest a hover tip gets before its text wraps (screen pixels).
const TIP_WIDTH: f32 = 560.0;

/// A `#[color]` tint's stripe: the colour, a little muted (#40).
pub fn tint_stripe([r, g, b, _]: [u8; 4]) -> Color32 {
    mix(NODE_FILL, Color32::from_rgb(r, g, b), 0.85)
}

/// A `#[color]` tint's header fill: the node fill, tinted (#40).
pub fn tint_fill([r, g, b, _]: [u8; 4]) -> Color32 {
    mix(NODE_FILL, Color32::from_rgb(r, g, b), 0.18)
}

/// `a` moved towards `b` by `t` (0..1), per channel.
fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}

/// The colour stripe on a node's left edge.
pub fn kind_color(n: &Node) -> Color32 {
    match n.kind {
        Some(StmtKind::Param) => WARNING,
        Some(StmtKind::Out) => OK,
        Some(StmtKind::Block) => theme::BLOCK,
        Some(StmtKind::Pass) => theme::PASS,
        None => DIM,
        _ => TEXT,
    }
}

/// The stroke of a wire that is not highlighted, in its source type's
/// colour `c`: a secondary wire (#42) is thinner and dimmer.
pub fn wire_stroke(c: Color32, secondary: bool) -> Stroke {
    if secondary {
        Stroke::new(1.2, c.gamma_multiply(0.35))
    } else {
        Stroke::new(1.5, c.gamma_multiply(0.55))
    }
}

/// Dash and gap lengths of a secondary wire at `zoom` (screen pixels).
pub fn dash(zoom: f32) -> (f32, f32) {
    ((6.0 * zoom).max(3.0), (4.0 * zoom).max(2.0))
}

/// The wire from `a` to `b` as a polyline along its bezier (screen pixels),
/// for dashing and hit-testing.
pub fn wire_points(a: Pos2, b: Pos2, zoom: f32) -> Vec<Pos2> {
    wire_shape(a, b, zoom, Stroke::NONE).flatten(Some(0.5))
}

/// The screen rect the wire from `a` to `b` stays inside: the bounds of its
/// bezier's control points, since a bezier lies in their convex hull.
pub fn wire_bounds(a: Pos2, b: Pos2, zoom: f32) -> Rect {
    Rect::from_points(&wire_shape(a, b, zoom, Stroke::NONE).points)
}

/// Whether any of the wire from `a` to `b`, `width` wide, can show in `clip`.
pub fn wire_visible(a: Pos2, b: Pos2, zoom: f32, width: f32, clip: Rect) -> bool {
    wire_bounds(a, b, zoom).expand(width + 1.0).intersects(clip)
}

/// Draw the wire from `a` to `b`, solid or `dashed`.
fn draw_wire(painter: &Painter, a: Pos2, b: Pos2, zoom: f32, stroke: Stroke, dashed: bool) {
    if dashed {
        let (d, g) = dash(zoom);
        painter.extend(Shape::dashed_line(&wire_points(a, b, zoom), stroke, d, g));
    } else {
        painter.add(wire_shape(a, b, zoom, stroke));
    }
}

fn wire_shape(a: Pos2, b: Pos2, zoom: f32, stroke: Stroke) -> CubicBezierShape {
    let dx = ((b.x - a.x).abs() * 0.5).max(40.0 * zoom);
    CubicBezierShape::from_points_stroke(
        [a, a + vec2(dx, 0.0), b - vec2(dx, 0.0), b],
        false,
        Color32::TRANSPARENT,
        stroke,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [`layout_with`] with no thumbnails shown.
    fn layout(
        nodes: &[Node],
        pins: &HashMap<NodeKey, Pos2>,
        positions: &mut HashMap<NodeKey, Pos2>,
        ch: f32,
    ) -> Vec<Rect> {
        layout_with(nodes, pins, positions, ch, &|_| false)
    }
    use crate::graph;
    use crate::graph::Form;

    fn close(a: Pos2, b: Pos2) -> bool {
        a.distance(b) < 1e-3
    }

    fn views() -> Vec<View> {
        let mut v = Vec::new();
        for zoom in [MIN_ZOOM, 0.5, 1.0, 1.37, MAX_ZOOM] {
            for pan in [vec2(0.0, 0.0), vec2(-310.5, 42.0), vec2(1200.0, -800.25)] {
                v.push(View { pan, zoom });
            }
        }
        v
    }

    #[test]
    fn screen_canvas_round_trip() {
        let origin = pos2(37.0, 120.0);
        for v in views() {
            for p in [pos2(0.0, 0.0), pos2(-50.0, 300.5), pos2(1024.0, -7.0)] {
                assert!(
                    close(v.to_canvas(origin, v.to_screen(origin, p)), p),
                    "{v:?}"
                );
                assert!(
                    close(v.to_screen(origin, v.to_canvas(origin, p)), p),
                    "{v:?}"
                );
            }
        }
        let v = View {
            pan: vec2(10.0, 20.0),
            zoom: 2.0,
        };
        assert!(close(
            v.to_screen(origin, pos2(5.0, 5.0)),
            pos2(57.0, 150.0)
        ));
    }

    #[test]
    fn zoom_keeps_the_cursor_point_fixed() {
        let origin = pos2(10.0, 30.0);
        for mut v in views() {
            for at in [pos2(10.0, 30.0), pos2(400.0, 250.0), pos2(913.0, 77.0)] {
                for factor in [0.5, 0.9, 1.1, 3.0] {
                    let before = v.to_canvas(origin, at);
                    v.zoom_around(origin, at, factor);
                    assert!((MIN_ZOOM..=MAX_ZOOM).contains(&v.zoom));
                    assert!(close(v.to_canvas(origin, at), before), "{v:?} {factor}");
                }
            }
        }
        let mut v = View::default();
        v.zoom_around(origin, origin, 100.0);
        assert_eq!(v.zoom, MAX_ZOOM);
        v.zoom_around(origin, origin, 0.0001);
        assert_eq!(v.zoom, MIN_ZOOM);
    }

    #[test]
    fn fit_shows_all_bounds_centred() {
        let viewport = Rect::from_min_size(pos2(100.0, 50.0), vec2(800.0, 600.0));
        for b in [
            Rect::from_min_max(pos2(-200.0, -100.0), pos2(1800.0, 900.0)),
            Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, 40.0)),
            Rect::from_min_max(pos2(500.0, 500.0), pos2(9000.0, 520.0)),
        ] {
            let v = View::fit(b, viewport, 20.0);
            let on_screen = v.rect_to_screen(viewport.min, b);
            assert!(close(on_screen.center(), viewport.center()), "{b:?}");
            assert!(v.zoom <= 1.0 && v.zoom >= MIN_ZOOM);
            if v.zoom > MIN_ZOOM {
                assert!(viewport.shrink(19.9).contains_rect(on_screen), "{b:?}");
            }
        }
        // Small graphs are not blown up past 100%.
        let small = Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 40.0));
        assert_eq!(View::fit(small, viewport, 20.0).zoom, 1.0);
        // A huge graph stops at the minimum zoom.
        let huge = Rect::from_min_size(pos2(0.0, 0.0), vec2(1e5, 10.0));
        assert_eq!(View::fit(huge, viewport, 20.0).zoom, MIN_ZOOM);
    }

    fn nodes_of(src: &str) -> Vec<Node> {
        graph::build(src, &crate::doc::compile_at(src, 16)).nodes
    }

    fn sample() -> Vec<Node> {
        nodes_of("param k = 2\nlet a = fbm(uv, freq=k)\nlet b = a * 2\nout b = b\nout y = a")
    }

    /// Every node kind with a value to show offers a preview (#86); scalar
    /// params, `uv` and error nodes do not.
    #[test]
    fn previews_are_offered_on_every_kind_with_a_picture() {
        let nodes = nodes_of(
            "param k = 2\nparam off: vec2 = vec2(0.5, 0.5) in -1.0..1.0\nparam tint: color = #fc8\nlet a = fbm(uv + off, freq=k)\nblock m(v: float = a) -> o: float {\n    v\n}\nout y = m.o * tint\n",
        );
        let offered: Vec<&str> = nodes
            .iter()
            .filter(|n| can_preview(n))
            .map(|n| n.name.as_str())
            .collect();
        assert_eq!(offered, ["off", "tint", "a", "m", "y"]);
        // Call and expression nodes (#85) both offer one.
        let lets = nodes_of("let c = fbm(uv)\nlet e = c * 2.0\nout y = e\n");
        let c = lets.iter().find(|n| n.name == "c").unwrap();
        let e = lets.iter().find(|n| n.name == "e").unwrap();
        assert!(matches!(c.form, Form::Call { .. }) && can_preview(c));
        assert!(matches!(e.form, Form::Expr(_)) && can_preview(e));
        let broken = nodes_of("let a = fbm(uv\nout y = uv.x\n");
        assert!(broken.iter().all(|n| n.broken.is_none() || !can_preview(n)));
    }

    #[test]
    fn layout_and_hit_testing() {
        let nodes = sample();
        let mut pos = HashMap::new();
        let rects = layout(&nodes, &HashMap::new(), &mut pos, 8.0);
        // Instances (#108) sit by their owners and keep no position.
        let placed = nodes.iter().filter(|n| n.instance.is_none()).count();
        assert_eq!(pos.len(), placed, "a let and an out may share a name");
        for (i, a) in rects.iter().enumerate() {
            for b in &rects[i + 1..] {
                assert!(!a.intersects(*b), "auto-layout overlaps: {a:?} {b:?}");
            }
        }
        let idx = |name: &str, kind: Option<StmtKind>| {
            nodes
                .iter()
                .position(|n| n.name == name && n.kind == kind)
                .unwrap()
        };
        let a = idx("a", Some(StmtKind::Let));
        let out_b = idx("b", Some(StmtKind::Out));
        let k = idx("k", Some(StmtKind::Param));
        let slop = PORT_R + 2.0;
        assert_eq!(
            hit(&nodes, &rects, rects[a].center(), slop),
            Some(Hit::Body(a))
        );
        // `a` is a call node (#85): its ports sit on its rows.
        assert_eq!(
            hit(
                &nodes,
                &rects,
                out_port(&nodes[a], rects[a], 0, 1.0) + vec2(2.0, 1.0),
                slop
            ),
            Some(Hit::Output(a, 0))
        );
        assert_eq!(
            hit(&nodes, &rects, in_port(&nodes[a], rects[a], 1, 1.0), slop),
            Some(Hit::Input(a, 1))
        );
        // `out` nodes have no output port and params no input port.
        assert_eq!(
            hit(&nodes, &rects, rects[out_b].right_center(), slop),
            Some(Hit::Body(out_b))
        );
        assert_eq!(
            hit(
                &nodes,
                &rects,
                rects[k].left_center() - vec2(2.0, 0.0),
                slop
            ),
            None
        );
        let b = bounds(&rects).unwrap();
        assert!(rects.iter().all(|r| b.contains_rect(*r)));
        assert_eq!(hit(&nodes, &rects, b.max + vec2(50.0, 50.0), slop), None);
    }

    #[test]
    fn the_pass_badge_has_its_own_slot() {
        let src = "pass weathered = erode_thermal(uv.x, steps=6) with res=128
let plain = weathered * 2.0
out o = plain
";
        let nodes = nodes_of(src);
        let find = |name: &str| nodes.iter().find(|n| n.name == name).unwrap();
        let (w, p) = (find("weathered"), find("plain"));
        assert_eq!(w.multipass, ["erode_thermal"]);
        assert!(p.multipass.is_empty() && badge_rect(p, Rect::ZERO, 1.0).is_none());
        let ch = 8.0;
        for z in [0.5, 1.0, 1.5, 2.0] {
            let size = node_size(w, ch) * z;
            let r = Rect::from_min_size(pos2(10.0, 20.0), size);
            let b = badge_rect(w, r, z).unwrap();
            // The name ends a gap before the badge, which ends before the
            // error dot's place.
            let name_end = r.left() + (STRIPE + PAD) * z + w.name.chars().count() as f32 * ch * z;
            assert!(name_end + BADGE_GAP * z <= b.left() + 1e-3, "zoom {z}");
            assert!(b.right() <= r.right() - (DOT_X + 3.0) * z, "zoom {z}");
            assert!(r.contains_rect(b));
            // The whole name is drawn.
            assert_eq!(fit_name(&w.name, title_room(w, r, z), ch * z), w.name);
        }
    }

    #[test]
    fn a_name_too_long_for_its_room_ends_in_an_ellipsis() {
        assert_eq!(fit_name("weathered", 72.0, 8.0), "weathered");
        assert_eq!(fit_name("weathered", 71.0, 8.0), "weather…");
        assert_eq!(fit_name("weathered", 40.0, 8.0), "weat…");
        assert_eq!(fit_name("weathered", 8.0, 8.0), "…");
        assert_eq!(fit_name("weathered", 0.0, 8.0), "…");
    }

    #[test]
    fn fit_bounds_include_thumbnails() {
        let nodes = nodes_of(BLOCKS);
        let rects = layout(&nodes, &HashMap::new(), &mut HashMap::new(), 8.0);
        let m = nodes.iter().position(|n| n.name == "mix2").unwrap();
        // Put the previewed block lowest, so its thumbnail sticks out.
        let mut rects = rects;
        let low = rects.iter().map(|r| r.bottom()).fold(0.0, f32::max);
        rects[m] = rects[m].translate(vec2(0.0, low + 100.0 - rects[m].top()));
        let thumb = crate::thumbs::rect_under(rects[m], 1.0);
        let plain = bounds(&fit_rects(&nodes, &rects, |_| false)).unwrap();
        assert!(!plain.contains_rect(thumb));
        let framed = bounds(&fit_rects(&nodes, &rects, |n| n.name == "mix2")).unwrap();
        assert!(framed.contains_rect(thumb));
        assert!(rects.iter().all(|r| framed.contains_rect(*r)));
    }

    #[test]
    fn auto_layout_leaves_room_for_thumbnails() {
        // #142: with every node showing a thumbnail, none sits under the
        // next node's box or thumbnail.
        let nodes = nodes_of(BLOCKS);
        let all = |n: &Node| n.instance.is_none() && n.transient.is_none();
        let rects = layout_with(&nodes, &HashMap::new(), &mut HashMap::new(), 8.0, &all);
        let placed: Vec<usize> = (0..nodes.len()).filter(|&i| all(&nodes[i])).collect();
        for &i in &placed {
            let t = crate::thumbs::rect_for(&nodes[i], rects[i], 1.0);
            for &j in &placed {
                if j != i {
                    let other = footprint(&nodes[j], rects[j], &all);
                    assert!(
                        !t.intersects(other),
                        "{}'s thumbnail meets {}",
                        nodes[i].name,
                        nodes[j].name
                    );
                }
            }
        }
        // Without thumbnails the layout is as before: tighter.
        let plain = layout(&nodes, &HashMap::new(), &mut HashMap::new(), 8.0);
        let low = |r: &[Rect]| r.iter().map(|r| r.bottom()).fold(0.0, f32::max);
        assert!(low(&plain) < low(&rects));
    }

    #[test]
    fn stored_positions_survive_and_new_nodes_avoid_them() {
        let nodes = sample();
        let mut pos = HashMap::new();
        let a = nodes.iter().position(|n| n.name == "a").unwrap();
        // The user dragged `a` to where `k`'s auto-layout slot is.
        pos.insert(key(&nodes[a]), pos2(0.0, 0.0));
        let rects = layout(&nodes, &HashMap::new(), &mut pos, 8.0);
        assert_eq!(rects[a].min, pos2(0.0, 0.0));
        for (i, r) in rects.iter().enumerate() {
            if i != a {
                assert!(!r.intersects(rects[a]), "{} overlaps a", nodes[i].name);
            }
        }
        // A recompile keeps every position.
        assert_eq!(layout(&nodes, &HashMap::new(), &mut pos, 8.0), rects);
    }

    #[test]
    fn pos_attributes_place_nodes_and_win_over_the_session() {
        let src =
            "#[pos(400, -40)]\nparam k = 2\n#[preview, pos(1)]\nlet a = fbm(uv, freq=k)\nout a = a";
        let p = isoline_lang::parser::parse(src);
        let nodes = nodes_of(src);
        let pins = pins(&p.file);
        let find = |name: &str, kind| {
            nodes
                .iter()
                .position(|n| n.name == name && n.kind == Some(kind))
                .unwrap()
        };
        let k = find("k", StmtKind::Param);
        let a = find("a", StmtKind::Let);
        let out_a = find("a", StmtKind::Out);
        // Only the well-formed pos counts; the malformed one is auto-laid-out.
        assert_eq!(pins.len(), 1);
        let mut pos = HashMap::new();
        pos.insert(key(&nodes[k]), pos2(0.0, 0.0));
        let rects = layout(&nodes, &pins, &mut pos, 8.0);
        assert_eq!(rects[k].min, pos2(400.0, -40.0));
        assert!(!rects[a].intersects(rects[out_a]));
        assert_eq!(stmt_of(&p.file, &key(&nodes[out_a])), Some(2));
        assert_eq!(stmt_of(&p.file, &key(&nodes[a])), Some(1));
    }

    #[test]
    fn a_move_snaps_and_skips_unmoved_nodes() {
        let src = "#[pos(40, 60)]\nlet a = uv * 2\nlet b = 1\nout a = a";
        let p = isoline_lang::parser::parse(src);
        let g = graph::build(src, &crate::doc::compile_at(src, 16));
        let nodes = &g.nodes;
        let mut c = Canvas {
            pins: pins(&p.file),
            ..Canvas::default()
        };
        let base = layout(nodes, &c.pins, &mut c.positions, 8.0);
        let keys: Vec<NodeKey> = nodes.iter().map(key).collect();
        let a = nodes.iter().position(|n| n.name == "a").unwrap();
        let uv = nodes.iter().position(|n| n.kind.is_none()).unwrap();
        // `a` snaps back onto its own grid point, so nothing is written for
        // it; `uv` is `a`'s own (#108) and keeps its offset, so nothing is
        // written for it either; the others move to grid points.
        assert!(nodes[uv].instance.as_ref().is_some_and(|i| i.auto));
        let (place, inst) = c.release_move(&g, &base, &keys, vec2(-6.0, 9.0));
        assert!(inst.is_empty());
        assert!(place.iter().all(|(k, ..)| k != &keys[a] && k.kind != "uv"));
        assert!(place.iter().all(|(_, x, y)| x % 20 == 0 && y % 20 == 0));
        assert_eq!(place.len(), nodes.len() - 2);
        assert!(!c.positions.contains_key(&keys[uv]));
        let (place, _) = c.release_move(&g, &base, &keys[a..=a], vec2(31.0, 0.0));
        assert_eq!(place, [(keys[a].clone(), 80, 60)]);
    }

    #[test]
    fn uv_instances_sit_by_their_owner_and_move_by_offset() {
        let src = "#[pos(200, 40), uv(-160, 0)]\nlet a = uv * 2\n#[pos(200, 160)]\nlet b = uv.x\nout o = a.x + b\n";
        let g = graph::build(src, &crate::doc::compile_at(src, 16));
        let nodes = &g.nodes;
        let mut c = Canvas {
            pins: pins(&isoline_lang::parser::parse(src).file),
            ..Canvas::default()
        };
        let base = layout(nodes, &c.pins, &mut c.positions, 8.0);
        let keys: Vec<NodeKey> = nodes.iter().map(key).collect();
        let at = |n: &str| keys.iter().position(|k| k.name == n).unwrap();
        let (a, own) = (at("a"), at("uv@let a"));
        assert_eq!(base[own].min, pos2(40.0, 40.0));
        // #170: moving the owner alone writes its `#[pos]`, and its uv node
        // stays where it is: a new offset.
        let (place, inst) = c.release_move(&g, &base, &keys[a..=a], vec2(40.0, 0.0));
        assert_eq!(place, [(keys[a].clone(), 240, 40)]);
        assert_eq!(
            inst,
            [crate::instances::Change::Set {
                owner: 0,
                name: "uv".into(),
                at: (-200, 0)
            }]
        );
        let t = crate::instances::apply(
            &placement::set_positions(src, &isoline_lang::parser::parse(src).file, &[(0, 240, 40)]),
            &inst,
        );
        let g2 = graph::build(&t, &crate::doc::compile_at(&t, 16));
        let mut c2 = Canvas {
            pins: pins(&isoline_lang::parser::parse(&t).file),
            ..Canvas::default()
        };
        let moved = layout(&g2.nodes, &c2.pins, &mut c2.positions, 8.0);
        let own2 = g2
            .nodes
            .iter()
            .map(key)
            .position(|k| k.name == "uv@let a")
            .unwrap();
        assert_eq!(moved[own2].min, base[own].min);
        // The same for a reader without `#[uv]` (an auto node): it is
        // written where it stood.
        let bi = at("b");
        let (_, inst) = c.release_move(&g, &base, &keys[bi..=bi], vec2(0.0, 40.0));
        assert_eq!(
            inst,
            [crate::instances::Change::Set {
                owner: 1,
                name: "uv".into(),
                at: (-160, -40)
            }]
        );
        // Moving both keeps the offset: only the owner's `#[pos]` changes.
        let both = [keys[a].clone(), keys[own].clone()];
        let (place, inst) = c.release_move(&g, &base, &both, vec2(40.0, 0.0));
        assert_eq!(place.len(), 1);
        assert!(inst.is_empty());
        // Moving the instance alone writes its new offset.
        let (place, inst) = c.release_move(&g, &base, &keys[own..=own], vec2(0.0, -41.0));
        assert!(place.is_empty());
        assert_eq!(
            inst,
            [crate::instances::Change::Set {
                owner: 0,
                name: "uv".into(),
                at: (-160, -40)
            }]
        );
    }

    /// #169, #170: two readers whose `uv` nodes land on one spot share one
    /// node: selecting either selects both, moving it moves the `uv` of
    /// both, and deleting it disconnects both. An unpinned reader is pinned
    /// when its `uv` node is placed, so auto-layout can't move it later.
    #[test]
    fn a_shared_uv_node_selects_moves_and_deletes_as_one() {
        let src = "#[pos(200, 0), uv(-160, 0)]
let a = fbm(uv)
#[pos(200, 120), uv(-160, -120)]
let b = worley(uv, freq=4)
let c = uv.x
out o = a + b + c
";
        let g = graph::build(src, &crate::doc::compile_at(src, 16));
        let nodes = &g.nodes;
        let mut c = Canvas {
            pins: pins(&isoline_lang::parser::parse(src).file),
            ..Canvas::default()
        };
        let base = layout(nodes, &c.pins, &mut c.positions, 8.0);
        let keys: Vec<NodeKey> = nodes.iter().map(key).collect();
        let at = |n: &str| keys.iter().position(|k| k.name == n).unwrap();
        let (ua, ub, uc) = (at("uv@let a"), at("uv@let b"), at("uv@let c"));
        let first = crate::instances::shared(nodes, &base);
        assert_eq!(first[ua], first[ub]);
        assert_ne!(first[ua], first[uc]);
        assert_eq!(crate::instances::group(&first, ub), [ua, ub]);
        // Selecting one selects its group, not the other uv.
        c.selection.insert(keys[ub].clone());
        c.join_shared(nodes, &first);
        assert!(c.selection.contains(&keys[ua]) && !c.selection.contains(&keys[uc]));
        // Moving it moves the uv of both readers, which stay put.
        let picked: Vec<NodeKey> = c.selection.iter().cloned().collect();
        let (place, inst) = c.release_move(&g, &base, &picked, vec2(0.0, 40.0));
        assert!(place.is_empty());
        let t = crate::instances::apply(src, &inst);
        assert!(
            t.starts_with(
                "#[pos(200, 0), uv(-160, 40)]
let a"
            ),
            "{t}"
        );
        assert!(
            t.contains(
                "#[pos(200, 120), uv(-160, -80)]
let b"
            ),
            "{t}"
        );
        let g2 = graph::build(&t, &crate::doc::compile_at(&t, 16));
        let mut c2 = Canvas {
            pins: pins(&isoline_lang::parser::parse(&t).file),
            ..Canvas::default()
        };
        let r2 = layout(&g2.nodes, &c2.pins, &mut c2.positions, 8.0);
        let k2: Vec<NodeKey> = g2.nodes.iter().map(key).collect();
        let at2 = |n: &str| k2.iter().position(|k| k.name == n).unwrap();
        assert_eq!(r2[at2("uv@let a")].min, pos2(40.0, 40.0));
        let f2 = crate::instances::shared(&g2.nodes, &r2);
        assert_eq!(f2[at2("uv@let a")], f2[at2("uv@let b")]);
        // Moving the unpinned reader `c`'s own uv pins `c` where it is.
        let (place, inst) = c.release_move(&g, &base, &keys[uc..=uc], vec2(0.0, 40.0));
        let ci = at("c");
        let corner = |r: Rect| (placement::snap(r.min.x), placement::snap(r.min.y));
        assert_eq!(
            place,
            [(keys[ci].clone(), corner(base[ci]).0, corner(base[ci]).1)]
        );
        assert_eq!(inst.len(), 1);
        // Deleting it disconnects both readers, as one text.
        let targets: Vec<_> = crate::instances::group(&first, ua)
            .into_iter()
            .filter_map(|j| crate::instances::target(&g, j))
            .collect();
        let t = crate::instances::delete(src, &targets).unwrap();
        assert!(
            t.starts_with(
                "#[pos(200, 0)]
let a = fbm()
#[pos(200, 120)]
let b = worley(freq=4)
"
            ),
            "{t}"
        );
        let g3 = graph::build(&t, &crate::doc::compile_at(&t, 16));
        let left: Vec<_> = g3
            .nodes
            .iter()
            .filter(|n| n.instance.is_some())
            .map(key)
            .collect();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].name, "uv@let c");
    }

    #[test]
    fn sync_keeps_the_last_good_pins_through_parse_errors() {
        let compile = |t: &str| crate::doc::compile_at(t, 16);
        let good = "#[pos(20, 40)]\nlet a = 1\nout a = a";
        let mut c = Canvas::default();
        c.sync(good, &compile(good));
        assert!(c.parse_ok());
        // Recovered (#49): the broken `let` is an error node, still pinned.
        let broken = "#[pos(60, 80)]\nlet a = (1\nout a = a";
        c.sync(broken, &compile(broken));
        assert!(c.parse_ok());
        let k = NodeKey {
            name: "a".into(),
            kind: ERROR_KIND,
        };
        assert_eq!(c.pins.get(&k), Some(&pos2(60.0, 80.0)));
        let file = compile(broken).file;
        assert_eq!(stmt_of(&file, &k), Some(file.stmts.len()));
        // Not recovered: the last good pins stay.
        let lost = "#[pos(90, 90)]\nlet a = {\nlet b = 1\nout a = a";
        c.sync(lost, &compile(lost));
        assert!(!c.parse_ok());
        assert_eq!(c.pins.get(&k), Some(&pos2(60.0, 80.0)));
        c.sync(good, &compile(good));
        assert_eq!(c.pins.values().next(), Some(&pos2(20.0, 40.0)));
        // A name error is not a parse error.
        let unknown = "#[pos(60, 80)]\nlet a = nope\nout a = a";
        c.sync(unknown, &compile(unknown));
        assert!(c.parse_ok());
        assert_eq!(c.pins.values().next(), Some(&pos2(60.0, 80.0)));
    }

    #[test]
    fn grid_coarsens_and_fades_when_zoomed_out() {
        assert_eq!(grid_step(1.0), (GRID, 1.0));
        let (step, alpha) = grid_step(MIN_ZOOM);
        assert!(step * MIN_ZOOM >= 12.0);
        assert!(alpha < 0.5);
    }

    const BLOCKS: &str = "\
param sea = 0.45
block terrain(freq: int = 6, sea: float = sea) -> (height: float, coast: float) {
    let h = ridged(uv, freq=freq, octaves=5)
    (height: h, coast: h |> smoothstep(sea - 0.02, sea + 0.02))
}
block mix2(a: float = terrain.coast, b: float = terrain.height, t: float = 0.5) -> m: float {
    mix(a, b, t)
}
let x = sea * 2
out o = mix2
";

    #[test]
    fn block_ports_grow_the_node_and_hit_by_index() {
        let nodes = nodes_of(BLOCKS);
        let idx = |n: &str| nodes.iter().position(|x| x.name == n).unwrap();
        let (t, m, x) = (idx("terrain"), idx("mix2"), idx("x"));
        let ch = 8.0;
        // Height grows with the port rows; the literal binding widens it.
        assert_eq!(port_rows(&nodes[t]), 2);
        assert_eq!(port_rows(&nodes[m]), 3);
        assert!(node_size(&nodes[m], ch).y > node_size(&nodes[t], ch).y);
        assert!(node_size(&nodes[t], ch).y > NODE_H);
        // `x = sea * 2` is an expression node: a row for `sea` (#85) and a
        // value row for its literal `2` (#94).
        assert_eq!(port_rows(&nodes[x]), 2);
        assert_eq!(
            node_size(&nodes[x], ch).y,
            HEADER_H + 2.0 * PORT_ROW + BODY_PAD
        );
        assert_eq!(
            binding_label(&nodes[m].inputs[2]).as_deref(),
            Some(" = 0.5")
        );
        assert_eq!(binding_label(&nodes[m].inputs[0]), None);
        let mut pos = HashMap::new();
        let rects = layout(&nodes, &HashMap::new(), &mut pos, ch);
        for (i, a) in rects.iter().enumerate() {
            for b in &rects[i + 1..] {
                assert!(!a.intersects(*b), "auto-layout overlaps: {a:?} {b:?}");
            }
        }
        let slop = PORT_R + 2.0;
        for k in 0..2 {
            let p = out_port(&nodes[t], rects[t], k, 1.0);
            assert!(rects[t].contains(p - vec2(1.0, 0.0)));
            assert_eq!(hit(&nodes, &rects, p, slop), Some(Hit::Output(t, k)));
        }
        for k in 0..3 {
            let p = in_port(&nodes[m], rects[m], k, 1.0);
            assert_eq!(hit(&nodes, &rects, p, slop), Some(Hit::Input(m, k)));
        }
        // Port positions scale with the zoom.
        let z = 2.0;
        let r2 = Rect::from_min_size(rects[m].min, rects[m].size() * z);
        let p1 = in_port(&nodes[m], rects[m], 2, 1.0) - rects[m].min;
        let p2 = in_port(&nodes[m], r2, 2, z) - r2.min;
        assert!((p2 - p1 * z).length() < 1e-3, "{p1:?} {p2:?}");
    }

    #[test]
    fn literal_inputs_get_widgets_that_take_wire_drops() {
        let nodes = nodes_of(BLOCKS);
        let idx = |n: &str| nodes.iter().position(|x| x.name == n).unwrap();
        let (t, m) = (idx("terrain"), idx("mix2"));
        let rects = layout(&nodes, &HashMap::new(), &mut HashMap::new(), 8.0);
        let pch = 7.0;
        // `t: float = 0.5` is a literal; `a` and `b` are wired.
        assert_eq!(widget_lit(&nodes[m].inputs[2]), Some(Lit::Float(0.5)));
        assert!(widget_rect(&nodes[m], rects[m], 0, pch).is_none());
        let w = widget_rect(&nodes[m], rects[m], 2, pch).unwrap();
        assert!(rects[m].contains_rect(w), "{w:?} in {:?}", rects[m]);
        let port = in_port(&nodes[m], rects[m], 2, 1.0);
        assert!(w.top() < port.y && port.y < w.bottom());
        // Dropping on the widget is dropping on its port; on the header it
        // is still the body.
        let slop = PORT_R + 2.0;
        assert_eq!(
            drop_hit(&nodes, &rects, w.center(), slop),
            Some(Hit::Input(m, 2))
        );
        assert_eq!(hit(&nodes, &rects, w.center(), slop), Some(Hit::Body(m)));
        let header = rects[m].center_top() + vec2(0.0, 4.0);
        assert_eq!(drop_hit(&nodes, &rects, header, slop), Some(Hit::Body(m)));
        // `freq: int = 6` is an int widget; `sea` is wired from the param.
        assert_eq!(widget_lit(&nodes[t].inputs[0]), Some(Lit::Int(6)));
        assert!(widget_rect(&nodes[t], rects[t], 1, pch).is_none());
    }

    /// Getting-started step 5 (#141): a wire dropped on the text of an
    /// expression node's `warp` row wires that row, not the first operand.
    #[test]
    fn a_wire_dropped_on_a_rows_text_wires_that_row() {
        let src = "param scale: int = 6 in 1..32\n\
            block cells(freq: int = scale, jitter: float = 0.9) -> h: float {\n    worley(uv, freq=freq, jitter=jitter)\n}\n\
            block warp(freq: int = 4, amount: float = 0.02) -> v: float {\n    fbm(uv, freq=freq)\n}\n\
            let invert2 = invert(warp)\n\
            let height = cells * mix(0.8, 1.0, warp)\n\
            out height = height\n";
        let compiled = crate::doc::compile_at(src, 16);
        let g = graph::build(src, &compiled);
        let nodes = &g.nodes;
        let idx = |n: &str| {
            nodes
                .iter()
                .position(|x| x.name == n && x.kind == Some(StmtKind::Let))
                .unwrap()
        };
        let (h, inv) = (idx("height"), idx("invert2"));
        let k = nodes[h]
            .inputs
            .iter()
            .position(|p| p.name == "warp")
            .unwrap();
        let rects = layout(nodes, &HashMap::new(), &mut HashMap::new(), 8.0);
        let slop = PORT_R + 2.0;
        let port = in_port(&nodes[h], rects[h], k, 1.0);
        // On the row's name, in the middle of the row, and near its right
        // edge: the row's input, all of them.
        for x in [port.x + 20.0, rects[h].center().x, rects[h].right() - 2.0] {
            let p = pos2(x, port.y + 3.0);
            assert_eq!(hit(nodes, &rects, p, slop), Some(Hit::Body(h)));
            assert_eq!(drop_hit(nodes, &rects, p, slop), Some(Hit::Input(h, k)));
        }
        // The header is still the body (the M5 "source input" rule).
        let header = rects[h].center_top() + vec2(0.0, 4.0);
        assert_eq!(drop_hit(nodes, &rects, header, slop), Some(Hit::Body(h)));
        // And the app's edit for that drop rewires `warp` only.
        let w = Wire::Port {
            from: inv,
            out: 0,
            to: h,
            input: k,
        };
        let done = isoline_edit::actions::wire(src, &compiled, &g, w, &HashMap::new()).unwrap();
        assert!(
            done.done
                .text
                .contains("let height = cells * mix(0.8, 1.0, invert2)"),
            "{}",
            done.done.text
        );
        // A collapsed node has no rows to drop on.
        let mut folded = nodes.clone();
        folded[h].collapsed = true;
        assert_eq!(
            input_row(&folded[h], rects[h], pos2(port.x + 20.0, port.y)),
            None
        );
    }

    #[test]
    fn block_bodies_refuse_drops_and_blocks_feed_plain_nodes() {
        let nodes = nodes_of(BLOCKS);
        let idx = |n: &str, k: StmtKind| {
            nodes
                .iter()
                .position(|x| x.name == n && x.kind == Some(k))
                .unwrap()
        };
        let (sea, t, m) = (
            idx("sea", StmtKind::Param),
            idx("terrain", StmtKind::Block),
            idx("mix2", StmtKind::Block),
        );
        let (x, o) = (idx("x", StmtKind::Let), idx("o", StmtKind::Out));
        assert!(
            can_connect(&nodes, sea, m)
                .unwrap_err()
                .contains("input ports")
        );
        assert!(can_connect(&nodes, t, x).is_ok());
        assert!(can_connect(&nodes, x, x).is_err());
        // Targets cover every input row (blocks, and the expression `x`'s
        // `sea` row, #85, and its literal's row, #94), and only those.
        let all = targets(&nodes, &mut |i, k| {
            if k == 0 { Ok(()) } else { Err(format!("{i}")) }
        });
        assert_eq!(all.len(), 2 + 3 + 2);
        assert!(all.keys().all(|&(i, _)| i == t || i == m || i == x));
        assert_eq!(all[&(m, 0)], Ok(()));
        assert_eq!(all[&(m, 2)], Err(format!("{m}")));
        assert!(can_connect(&nodes, sea, o).is_ok());
        assert!(can_connect(&nodes, x, o).is_ok());
    }

    #[test]
    fn wires_pulled_from_inputs_land_on_outputs() {
        let nodes = nodes_of(BLOCKS);
        let idx = |n: &str, k: StmtKind| {
            nodes
                .iter()
                .position(|x| x.name == n && x.kind == Some(k))
                .unwrap()
        };
        let (sea, t, o) = (
            idx("sea", StmtKind::Param),
            idx("terrain", StmtKind::Block),
            idx("o", StmtKind::Out),
        );
        // Sources cover every output port, of every kind of node.
        let all = sources(&nodes, &mut |i, _| {
            if i == t { Err("no".into()) } else { Ok(()) }
        });
        let ports: usize = nodes.iter().map(|n| n.outputs.len()).sum();
        assert_eq!(all.len(), ports);
        assert_eq!(all[&(t, 1)], Err("no".into()));
        assert_eq!(all[&(sea, 0)], Ok(()));
        assert!(!all.contains_key(&(o, 0)), "an out has no output");
        // A port is that output; a body is its only output, if it has one.
        assert_eq!(output_of(&nodes, Hit::Output(t, 1)), Some((t, 1)));
        assert_eq!(output_of(&nodes, Hit::Body(sea)), Some((sea, 0)));
        assert_eq!(output_of(&nodes, Hit::Body(t)), None, "two outputs");
        assert_eq!(output_of(&nodes, Hit::Body(o)), None);
        assert_eq!(output_of(&nodes, Hit::Input(t, 0)), None);
    }

    /// #176: a selected node's outline is painted after its value fields
    /// (a float and a vec2's component fields), so no field covers it.
    #[test]
    fn selection_outlines_draw_over_value_fields() {
        use egui::epaint::{RectShape, Shape};
        let src =
            "let s = bezier(uv, vec2(0.2, 0.8), vec2(0.5, 0.2), vec2(0.8, 0.8), 0.2)\nout o = s\n";
        let c = crate::doc::compile_at(src, 16);
        let g = crate::graph::build(src, &c);
        let subs: Vec<String> = g.nodes.iter().map(|n| n.op.clone()).collect();
        let mut canvas = Canvas::default();
        canvas.sync(src, &c);
        let s = g.nodes.iter().position(|n| n.name == "s").unwrap();
        canvas.selection.insert(key(&g.nodes[s]));
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 700.0));
        let mut shapes = Vec::new();
        for _ in 0..3 {
            let raw = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                let mut check = |_: usize, _: usize, _: usize, _: usize| Ok(());
                let tip = |_: usize| None;
                canvas.show(ui, screen, &g, &subs, None, &mut check, &tip);
            });
            out.textures_delta.clear();
            shapes = out.shapes;
        }
        let rects: Vec<RectShape> = shapes
            .into_iter()
            .filter_map(|c| match c.shape {
                Shape::Rect(r) => Some(r),
                _ => None,
            })
            .collect();
        let fields: Vec<usize> = (0..rects.len())
            .filter(|&j| rects[j].fill == WIDGET_FILL)
            .collect();
        // `p` is a chip; a, b and c two fields each, and `width` one.
        assert!(fields.len() >= 7, "{} value fields", fields.len());
        let outline = rects
            .iter()
            .rposition(|r| r.stroke.color == ACCENT && r.stroke.width == 2.0)
            .expect("the selection outline");
        assert!(
            fields.iter().all(|&f| f < outline),
            "the outline ({outline}) comes after every field ({fields:?})"
        );
    }

    #[test]
    fn box_select_replaces_adds_or_removes() {
        assert_eq!(SelectMode::of(false, false), SelectMode::Replace);
        assert_eq!(SelectMode::of(true, false), SelectMode::Add);
        assert_eq!(SelectMode::of(false, true), SelectMode::Remove);
        assert_eq!(SelectMode::of(true, true), SelectMode::Add);
        let start: HashSet<u8> = [1, 2].into();
        let run = |mode| {
            let mut s = start.clone();
            box_select(&mut s, [2, 3], mode);
            let mut v: Vec<u8> = s.into_iter().collect();
            v.sort_unstable();
            v
        };
        assert_eq!(run(SelectMode::Replace), [2, 3]);
        assert_eq!(run(SelectMode::Add), [1, 2, 3]);
        assert_eq!(run(SelectMode::Remove), [1]);
    }

    #[test]
    fn port_tips_show_types_and_sources() {
        let g = graph::build(BLOCKS, &crate::doc::compile_at(BLOCKS, 16));
        let idx = |n: &str| g.nodes.iter().position(|x| x.name == n).unwrap();
        let (t, m, o) = (idx("terrain"), idx("mix2"), idx("o"));
        assert_eq!(
            port_tip(&g, Hit::Output(t, 1)).unwrap(),
            "terrain.coast: float"
        );
        assert_eq!(
            port_tip(&g, Hit::Input(m, 0)).unwrap(),
            "a: float ← terrain.coast"
        );
        assert_eq!(port_tip(&g, Hit::Input(m, 2)).unwrap(), "t: float = 0.5");
        assert_eq!(
            port_tip(&g, Hit::Input(o, 0)).unwrap(),
            "in: float ← mix2.m"
        );
        assert_eq!(port_tip(&g, Hit::Body(o)), None);
    }

    /// #177: a constant expression is a number field showing its value,
    /// the expression in its tip; a bare `pi` is a wire from a `pi` node.
    #[test]
    fn constant_expressions_show_their_value() {
        let src = "let r = rotate(uv, tau / 4)
let s = rotate(uv, pi)
out o = r.x + s.x
";
        let g = graph::build(src, &crate::doc::compile_at(src, 16));
        let idx = |n: &str| g.nodes.iter().position(|x| x.name == n).unwrap();
        let (r, s) = (idx("r"), idx("s"));
        let angle = &g.nodes[r].inputs[1];
        let v = std::f64::consts::TAU / 4.0;
        assert_eq!(widget_lit(angle), Some(Lit::Float(v)));
        assert_eq!(constant_text(v), "1.5708");
        assert_eq!(
            port_tip(&g, Hit::Input(r, 1)).unwrap(),
            "angle: float = tau / 4 = 1.5708"
        );
        assert_eq!(port_tip(&g, Hit::Input(s, 1)).unwrap(), "angle: float ← pi");
        assert!(widget_lit(&g.nodes[s].inputs[1]).is_none());
    }

    /// #191: a new node's unwired shape and field inputs are empty ports
    /// with a muted hint, not read-only chips, and take no widget.
    #[test]
    fn placeholder_inputs_show_a_hint_not_a_chip() {
        use isoline_edit::palette::{FIELD_PLACEHOLDER, SDF_PLACEHOLDER};
        let src = format!(
            "let c = circle(uv, 0.2)\nlet u = union(c, {SDF_PLACEHOLDER})\nlet w = warp({FIELD_PLACEHOLDER}, vec2(0.0, 0.0))\nout o = fill(u) * w\n"
        );
        let g = graph::build(&src, &crate::doc::compile_at(&src, 16));
        let idx = |n: &str| g.nodes.iter().position(|x| x.name == n).unwrap();
        let (u, w) = (idx("u"), idx("w"));
        let (b, f) = (&g.nodes[u].inputs[1], &g.nodes[w].inputs[0]);
        assert!(matches!(b.binding, Binding::Placeholder(_)));
        assert_eq!(binding_label(b).as_deref(), Some(" shape"));
        assert_eq!(binding_label(f).as_deref(), Some(" field"));
        assert!(widget_lit(b).is_none() && widget_lit(f).is_none());
        assert_eq!(
            port_tip(&g, Hit::Input(u, 1)).unwrap(),
            format!("b: sdf · not connected: wire a shape in (stand-in: {SDF_PLACEHOLDER})")
        );
        // Only `c` reads `uv` for real: one `uv` node, and no edge into a
        // placeholder row.
        assert_eq!(g.nodes.iter().filter(|n| n.name == "uv").count(), 1);
        assert!(
            !g.edges
                .iter()
                .any(|e| (e.to, e.input) == (u, 1) || e.to == w)
        );
    }

    /// Every colour literal without its own input widget gets a swatch in the
    /// node's strip (#50): gradient stops, a colour param, a colour in an
    /// expression; never an attribute's colour.
    #[test]
    fn colour_literals_get_strip_swatches() {
        let src = "#[color(#ffb000)]\nparam tint = #fc8\n\nblock b(c: color = #102030, d = #fff * 0.5) -> o: color {\n    c * d + #000\n}\n\nout albedo = gradient_map(uv.x, [0.0: #1a1c2c, 0.5: #5d275d, 1.0: #ffcd75]) * tint\nout plain = uv.x\n";
        let nodes = nodes_of(src);
        let idx = |n: &str| nodes.iter().position(|x| x.name == n).unwrap();
        let hexes = |i: usize| -> Vec<String> {
            nodes[i]
                .swatches
                .iter()
                .map(|s| src[s.span.range()].to_string())
                .collect()
        };
        let (tint, b, albedo, plain) = (idx("tint"), idx("b"), idx("albedo"), idx("plain"));
        assert_eq!(
            hexes(tint),
            ["#fc8"],
            "the attribute colour is not a swatch"
        );
        // `c` has an input widget; `d`'s colour is inside an expression.
        assert_eq!(
            widget_lit(&nodes[b].inputs[0]).map(|l| matches!(l, Lit::Color(_))),
            Some(true)
        );
        assert_eq!(hexes(b), ["#fff", "#000"]);
        assert_eq!(hexes(albedo), ["#1a1c2c", "#5d275d", "#ffcd75"]);
        assert!(nodes[plain].swatches.is_empty());
        // The strip adds a row and fits inside the node; plain nodes keep their size.
        let ch = 8.0;
        assert_eq!(node_size(&nodes[plain], ch).y, NODE_H);
        assert_eq!(node_size(&nodes[albedo], ch).y, NODE_H + STRIP_H);
        let rects = layout(&nodes, &HashMap::new(), &mut HashMap::new(), ch);
        for i in [tint, b, albedo] {
            let r = rects[i];
            let mut last = r.left();
            for j in 0..nodes[i].swatches.len() {
                let w = swatch_rect(&nodes[i], r, j).unwrap();
                assert!(r.contains_rect(w), "{w:?} in {r:?}");
                assert!(w.left() >= last, "swatches run left to right");
                last = w.right();
                // Below the ports and the name.
                assert!(w.top() > in_port(&nodes[i], r, 0, 1.0).y);
                let (text, lit) = slot_lit(&nodes[i], swatch_slot(&nodes[i], j)).unwrap();
                assert_eq!(text, src[nodes[i].swatches[j].span.range()]);
                assert!(matches!(lit, Lit::Color(_)));
            }
            assert!(swatch_rect(&nodes[i], r, nodes[i].swatches.len()).is_none());
        }
        // Input slots still address the inputs.
        assert_eq!(
            slot_lit(&nodes[b], 0).map(|(t, _)| t).as_deref(),
            Some("#102030")
        );
        // A compact node's ports stay level with its name.
        let r = rects[albedo];
        assert_eq!(in_port(&nodes[albedo], r, 0, 1.0).y, r.top() + NODE_H * 0.5);
    }

    #[test]
    fn secondary_wires_are_thinner_dimmer_and_follow_the_curve() {
        let c = theme::type_color(None);
        let (solid, dashed) = (wire_stroke(c, false), wire_stroke(c, true));
        assert!(dashed.width < solid.width);
        assert!(dashed.color.a() < solid.color.a());
        // Dashes scale with the zoom, but never vanish.
        assert!(dash(1.0).0 > dash(0.5).0 && dash(0.25).0 >= 3.0);
        // The polyline runs from port to port.
        let (a, b) = (pos2(10.0, 20.0), pos2(200.0, 90.0));
        let pts = wire_points(a, b, 1.0);
        assert!(pts.len() > 4);
        assert!(close(pts[0], a) && close(*pts.last().unwrap(), b));
    }

    #[test]
    fn wires_are_picked_near_their_curve() {
        // A straight segment: distance to the nearest point on it.
        let seg = [pos2(0.0, 0.0), pos2(10.0, 0.0)];
        assert!((polyline_distance(&seg, pos2(5.0, 3.0)) - 3.0).abs() < 1e-5);
        assert!((polyline_distance(&seg, pos2(13.0, 4.0)) - 5.0).abs() < 1e-5);
        assert_eq!(polyline_distance(&[], pos2(0.0, 0.0)), f32::INFINITY);
        // Along a bezier, a point a few pixels off picks it; the nearest of
        // two wins; far away picks nothing.
        let a = wire_points(pos2(0.0, 0.0), pos2(200.0, 100.0), 1.0);
        let b = wire_points(pos2(0.0, 40.0), pos2(200.0, 140.0), 1.0);
        let mid_a = a[a.len() / 2];
        let paths = vec![a.clone(), b];
        assert_eq!(nearest_wire(&paths, mid_a + vec2(0.0, 3.0), 5.0), Some(0));
        assert_eq!(nearest_wire(&paths, pos2(200.0, 137.0), 5.0), Some(1));
        assert_eq!(nearest_wire(&paths, mid_a + vec2(0.0, 12.0), 5.0), None);
    }

    #[test]
    fn removing_a_wire_follows_its_target() {
        let g = graph::build(
            isoline_edit::fixtures::BLOCKS,
            &crate::doc::compile_at(isoline_edit::fixtures::BLOCKS, 16),
        );
        let find = |from: &str, to: &str| {
            *g.edges
                .iter()
                .find(|e| g.nodes[e.from].name == from && g.nodes[e.to].name == to)
                .unwrap()
        };
        // Into a block input: the #11 disconnect.
        let e = find("terrain", "shade");
        assert_eq!(
            remove_wire(&g.nodes, &e),
            Wire::Disconnect {
                node: e.to,
                input: e.input
            }
        );
        // Into an expression node's row: disconnected by row, so a literal
        // operand the wire replaced comes back (#94).
        let e = find("warp", "lit");
        assert_eq!(
            remove_wire(&g.nodes, &e),
            Wire::Disconnect {
                node: e.to,
                input: e.input
            }
        );
        // Into an `out`: unplug that one source.
        let o = find("shade", "albedo");
        assert_eq!(
            remove_wire(&g.nodes, &o),
            Wire::Unplug {
                from: o.from,
                out: o.out,
                to: o.to
            }
        );
        assert_eq!(
            source_label(&g.nodes, &find("terrain", "lit")),
            "terrain.height"
        );
        // A selected wire is found again in a rebuilt graph, by its ends.
        let k = wire_key(&g.nodes, &e);
        let again = graph::build(
            isoline_edit::fixtures::BLOCKS,
            &crate::doc::compile_at(isoline_edit::fixtures::BLOCKS, 16),
        );
        assert_eq!(find_wire(&again, &k).map(|w| again.edges[w]), Some(e));
        let gone = isoline_edit::fixtures::BLOCKS
            .replace("terrain.height.at(uv + warp)", "terrain.height.at(uv)");
        let gone = graph::build(&gone, &crate::doc::compile_at(&gone, 16));
        assert_eq!(find_wire(&gone, &k), None);
    }

    #[test]
    fn off_canvas_wires_are_culled_but_every_visible_one_is_kept() {
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(800.0, 600.0));
        for zoom in [0.25, 1.0, 2.0] {
            for (a, b) in [
                (pos2(100.0, 100.0), pos2(500.0, 300.0)),
                (pos2(-900.0, 50.0), pos2(-100.0, 400.0)),
                // Both ends off to the left and right: the curve crosses.
                (pos2(-300.0, 200.0), pos2(1200.0, 260.0)),
                (pos2(500.0, -50.0), pos2(-200.0, 900.0)),
                (pos2(100.0, -400.0), pos2(600.0, -30.0)),
            ] {
                let pts = wire_points(a, b, zoom);
                let bounds = wire_bounds(a, b, zoom);
                assert!(pts.iter().all(|p| bounds.expand(0.01).contains(*p)));
                let shows = pts.iter().any(|p| clip.expand(1.5).contains(*p));
                if shows {
                    assert!(wire_visible(a, b, zoom, 1.5, clip), "{a:?} {b:?} {zoom}");
                }
            }
            assert!(!wire_visible(
                pos2(-900.0, 50.0),
                pos2(-300.0, 400.0),
                zoom,
                1.5,
                clip
            ));
        }
    }

    /// The rename field puts its text row exactly over the node title, for
    /// block headers, compact nodes and collapsed blocks, at any zoom (#82).
    #[test]
    fn rename_field_lines_up_with_the_title() {
        let src =
            format!("{BLOCKS}#[collapsed]\nblock c(a: float = 1.0) -> o: float {{\n    a\n}}\n");
        let nodes = nodes_of(&src);
        let find = |name: &str| nodes.iter().find(|n| n.name == name).unwrap();
        let cases = [
            (find("terrain"), "block"),
            (find("sea"), "param"),
            (find("x"), "let"),
            (find("o"), "out"),
            (find("c"), "collapsed"),
        ];
        assert!(cases[4].0.collapsed && cases[4].0.is_block());
        assert!(!cases[1].0.is_block() && !cases[2].0.is_block());
        for (n, what) in cases {
            let size = node_size(n, 8.0);
            for z in [0.5, 1.0, 1.37, 2.0] {
                let r = Rect::from_min_size(pos2(103.25, -41.5), size * z);
                // The monospace row is a little taller than the font size.
                let row_h = theme::FONT_SIZE * z * 1.2;
                let band = title_band(n);
                let (field, m) = rename_field(r, band, z, row_h);
                let at = format!("{what} at zoom {z}");
                // Where the title is drawn: LEFT_CENTER at this point.
                let title = pos2(r.left() + (STRIPE + PAD) * z, r.top() + band * 0.5 * z);
                assert_eq!(m, m.round(), "{at}: egui rounds margins");
                assert!(m.x >= 1.0 && m.y >= 0.0, "{at}");
                assert!(
                    (m.x - 4.0 * z).abs() <= 0.5 || m.x == 1.0,
                    "{at}: margin scales"
                );
                let text = field.min + m;
                assert!(
                    (text.x - title.x).abs() < 1e-3,
                    "{at}: text starts at the title"
                );
                let mid = text.y + row_h * 0.5;
                assert!(
                    (mid - title.y).abs() < 1e-3,
                    "{at}: text row centred on the title"
                );
                assert!((field.height() - (row_h + 2.0 * m.y)).abs() < 1e-3, "{at}");
                assert!((field.center().y - title.y).abs() < 1e-3, "{at}");
                assert!(field.left() > r.left() && field.right() < r.right(), "{at}");
                assert!(
                    field.top() >= r.top() && field.bottom() <= r.bottom(),
                    "{at}"
                );
                assert!(
                    field.bottom() <= r.top() + band * z,
                    "{at}: inside the header"
                );
            }
        }
    }

    /// What happens to a field this frame, in [`run_fields`].
    enum Act {
        /// Nothing: the field keeps the keyboard.
        Idle,
        Key(egui::Key),
        /// A click at this point: on the canvas, away from the field.
        Click(Pos2),
    }

    /// Run the canvas's inline name and doc fields headlessly in `ctx`, an
    /// idle frame and then one frame per act, with the nodes at a fixed
    /// screen rectangle; each act's [`Output`] is returned.
    fn run_fields(
        ctx: &egui::Context,
        c: &mut Canvas,
        nodes: &[Node],
        acts: &[Act],
    ) -> Vec<Output> {
        let screen = vec![Rect::from_min_size(pos2(100.0, 100.0), vec2(200.0, 80.0)); nodes.len()];
        let font = FontId::monospace(theme::FONT_SIZE);
        let mut outs = Vec::new();
        for act in [Act::Idle].iter().chain(acts) {
            let mut input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 800.0))),
                ..Default::default()
            };
            match act {
                Act::Idle => {}
                Act::Key(k) => input.events.push(egui::Event::Key {
                    key: *k,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }),
                Act::Click(at) => {
                    input.events.push(egui::Event::PointerMoved(*at));
                    for pressed in [true, false] {
                        input.events.push(egui::Event::PointerButton {
                            pos: *at,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        });
                    }
                }
            }
            let mut out = Output::default();
            let mut full = ctx.run_ui(input, |ui| {
                c.rename_ui(ui, nodes, &screen, &font, &mut out);
                c.attr_ui(ui, nodes, &screen, &font, &mut out);
            });
            full.textures_delta.clear();
            outs.push(out);
        }
        // The idle frame lets a fresh field take the keyboard.
        outs.remove(0);
        outs
    }

    fn renamed_to(out: &Output) -> Option<(usize, &str)> {
        match &out.op {
            Some(NodeOp::Rename { stmt, to }) => Some((*stmt, to.as_str())),
            _ => None,
        }
    }

    /// #168: Enter and a click elsewhere both commit the name typed into a
    /// node's title; Esc drops it.
    #[test]
    fn a_rename_commits_on_enter_or_click_away_and_esc_cancels() {
        let nodes = nodes_of("let a = uv.x\nout o = a\n");
        let a = nodes.iter().position(|n| n.name == "a").unwrap();
        let nodes = vec![nodes[a].clone()];
        let stmt = nodes[0].stmt.unwrap();
        let away = pos2(700.0, 600.0);
        for (act, want) in [
            (Act::Key(Key::Enter), Some("bump")),
            (Act::Click(away), Some("bump")),
            (Act::Key(Key::Escape), None),
        ] {
            let (ctx, mut c) = (egui::Context::default(), Canvas::default());
            c.start_rename(&nodes[0]);
            let outs = run_fields(&ctx, &mut c, &nodes, &[Act::Idle]);
            assert!(outs[0].op.is_none(), "nothing while typing");
            assert!(c.renaming.is_some(), "the field stays open while focused");
            c.renaming.as_mut().unwrap().buf = "  bump ".into();
            let outs = run_fields(&ctx, &mut c, &nodes, &[Act::Idle, act]);
            assert!(outs[0].op.is_none());
            assert_eq!(renamed_to(&outs[1]), want.map(|w| (stmt, w)));
            assert!(c.renaming.is_none(), "the field closes");
        }
    }

    /// #168: a name the rename refuses (a builtin, say) is still handed to
    /// it on a click away, so it reports why and keeps the old name; an
    /// unchanged name asks for nothing.
    #[test]
    fn a_click_away_hands_any_new_name_to_the_rename() {
        let src = "let a = uv.x\nout o = a\n";
        let nodes = nodes_of(src);
        let a = nodes.iter().position(|n| n.name == "a").unwrap();
        let nodes = vec![nodes[a].clone()];
        let away = pos2(20.0, 20.0);
        let (ctx, mut c) = (egui::Context::default(), Canvas::default());
        c.start_rename(&nodes[0]);
        run_fields(&ctx, &mut c, &nodes, &[]);
        c.renaming.as_mut().unwrap().buf = "fbm".into();
        let outs = run_fields(&ctx, &mut c, &nodes, &[Act::Click(away)]);
        let (stmt, to) = renamed_to(&outs[0]).expect("the rename is asked for");
        let compiled = crate::doc::compile_at(src, 16);
        let e = isoline_edit::refactor::rename(src, &compiled, stmt, to).unwrap_err();
        assert!(e.contains("builtin"), "{e}");

        c.start_rename(&nodes[0]);
        run_fields(&ctx, &mut c, &nodes, &[]);
        let outs = run_fields(&ctx, &mut c, &nodes, &[Act::Click(away)]);
        assert!(outs[0].op.is_none(), "same name: no edit");
        assert!(c.renaming.is_none());
    }

    /// #168: the doc editor sets `#[doc]` on Enter or a click away, and
    /// changes nothing on Esc.
    #[test]
    fn the_doc_editor_commits_on_click_away_and_esc_cancels() {
        let nodes = nodes_of("let a = uv.x\nout o = a\n");
        let a = nodes.iter().position(|n| n.name == "a").unwrap();
        let nodes = vec![nodes[a].clone()];
        let stmt = nodes[0].stmt.unwrap();
        for (act, want) in [
            (Act::Key(Key::Enter), true),
            (Act::Click(pos2(700.0, 600.0)), true),
            (Act::Key(Key::Escape), false),
        ] {
            let (ctx, mut c) = (egui::Context::default(), Canvas::default());
            c.open_attr(AttrEdit::Doc {
                key: key(&nodes[0]),
                buf: String::new(),
                fresh: true,
            });
            run_fields(&ctx, &mut c, &nodes, &[]);
            match c.attr_edit.as_mut() {
                Some(AttrEdit::Doc { buf, .. }) => *buf = " the x ramp ".into(),
                _ => panic!("the doc editor stays open"),
            }
            let outs = run_fields(&ctx, &mut c, &nodes, &[Act::Idle, act]);
            assert!(outs[0].attr.is_none());
            let got = match &outs[1].attr {
                Some(AttrChange::Doc { stmt: s, text }) => {
                    assert_eq!((*s, text.as_str()), (stmt, "the x ramp"));
                    true
                }
                Some(_) => panic!("not a doc change"),
                None => false,
            };
            assert_eq!(got, want);
            assert!(c.attr_edit.is_none(), "the editor closes");
        }
    }

    #[test]
    fn a_drop_finds_the_path_row_under_it() {
        let rows = [
            (
                0,
                0,
                Rect::from_min_size(pos2(10.0, 10.0), vec2(100.0, 16.0)),
            ),
            (
                0,
                1,
                Rect::from_min_size(pos2(10.0, 30.0), vec2(100.0, 16.0)),
            ),
            (
                2,
                0,
                Rect::from_min_size(pos2(300.0, 10.0), vec2(100.0, 16.0)),
            ),
        ];
        // Rows (0, 0) and (2, 0) take paths; (0, 1) is a number.
        let is_path = |i: usize, k: usize| k == 0 && i != 1;
        assert_eq!(path_row_at(&rows, pos2(50.0, 18.0), is_path), Some((0, 0)));
        assert_eq!(path_row_at(&rows, pos2(350.0, 20.0), is_path), Some((2, 0)));
        assert_eq!(path_row_at(&rows, pos2(50.0, 38.0), is_path), None);
        assert_eq!(path_row_at(&rows, pos2(200.0, 18.0), is_path), None);
    }

    #[test]
    fn a_path_shows_its_end() {
        assert_eq!(cut_start("Frame 83.png", 20), "Frame 83.png");
        assert_eq!(cut_start("Frame 83.png", 12), "Frame 83.png");
        assert_eq!(cut_start("Frame 83.png", 8), "… 83.png");
        assert_eq!(cut_start("abc", 1), "…");
        let name = file_name("C:/Users/x/Downloads/Frame 83.png");
        assert_eq!(cut_start(name, 10), "…me 83.png");
    }

    const GRAB: &str = "#[preview]\nlet a = fbm(uv, freq=3)\nlet b = a * 0.5\nout o = b\n";

    /// A press on a node's thumbnail or subtitle grabs the node (#175);
    /// boxes and ports still win, and the empty canvas is still empty.
    #[test]
    fn thumbnail_and_subtitle_grab_their_node() {
        let c = crate::doc::compile_at(GRAB, 64);
        let g = crate::graph::build(GRAB, &c);
        let nodes = g.nodes.as_slice();
        let a = nodes.iter().position(|n| n.name == "a").unwrap();
        let b = nodes.iter().position(|n| n.name == "b").unwrap();
        let rects = layout_with(nodes, &HashMap::new(), &mut HashMap::new(), 7.0, &|n| {
            n.name == "a"
        });
        let slop = PORT_R + 5.0;
        let sub = Some(vec2(30.0, 12.0));
        let grip_of = |i: usize, r: Rect| grip(&nodes[i], r, 1.0, sub, i == a);
        let no_grip = |_: usize, _: Rect| None;
        let t = crate::thumbs::rect_for(&nodes[a], rects[a], 1.0);
        // The bug: the thumbnail is outside the box, so it was empty canvas.
        assert_eq!(hit(nodes, &rects, t.center(), slop), None);
        assert_eq!(grab_hit(nodes, &rects, t.center(), slop, &no_grip), None);
        assert_eq!(
            grab_hit(nodes, &rects, t.center(), slop, &grip_of),
            Some(Hit::Body(a))
        );
        // The subtitle, and the gap between it and the box.
        let under = rects[a].center_bottom() + vec2(0.0, 2.0);
        assert_eq!(
            grab_hit(nodes, &rects, under, slop, &grip_of),
            Some(Hit::Body(a))
        );
        // A node with only a subtitle is grabbed by it; with neither, not.
        let below_b = rects[b].center_bottom() + vec2(0.0, 10.0);
        assert_eq!(
            grab_hit(nodes, &rects, below_b, slop, &grip_of),
            Some(Hit::Body(b))
        );
        let bare = |i: usize, r: Rect| grip(&nodes[i], r, 1.0, None, i == a);
        assert_eq!(grab_hit(nodes, &rects, below_b, slop, &bare), None);
        assert_eq!(grip(&nodes[b], rects[b], 1.0, None, false), None);
        // Away from every grip, the canvas is empty.
        let far = t.right_bottom() + vec2(200.0, 200.0);
        assert_eq!(grab_hit(nodes, &rects, far, slop, &grip_of), None);
        // A box over another node's thumbnail wins.
        let mut over = rects.clone();
        over[b] = Rect::from_center_size(t.center(), vec2(20.0, 20.0));
        assert_eq!(
            grab_hit(nodes, &over, t.center(), slop, &grip_of),
            Some(Hit::Body(b))
        );
    }

    /// Drives [`Canvas::show`] headless (#175), with the thumbnails of its
    /// source's `#[preview]` nodes shown.
    struct Harness {
        ctx: egui::Context,
        canvas: Canvas,
        graph: Graph,
        subs: Vec<String>,
        thumbs: crate::thumbs::Thumbs,
        screen: Rect,
        time: f64,
        ch: f32,
        /// The port font's advance, for [`widget_rect`].
        pch: f32,
        /// The modifiers held through each frame.
        mods: Modifiers,
        /// The widget given the keyboard before the canvas runs, each frame.
        focus: Option<Id>,
        /// What the last frame painted.
        shapes: Vec<egui::epaint::ClippedShape>,
    }

    impl Harness {
        fn new(src: &str) -> Harness {
            let c = crate::doc::compile_at(src, 64);
            let graph = crate::graph::build(src, &c);
            let subs = graph.nodes.iter().map(|n| n.op.clone()).collect();
            let mut canvas = Canvas::default();
            canvas.sync(src, &c);
            let mut thumbs = crate::thumbs::Thumbs::default();
            thumbs.sync(true, &c);
            let ctx = egui::Context::default();
            crate::theme::apply(&ctx);
            canvas.view = View {
                pan: vec2(40.0, 40.0),
                zoom: 1.0,
            };
            let mut h = Harness {
                ctx,
                canvas,
                graph,
                subs,
                thumbs,
                screen: Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 800.0)),
                time: 0.0,
                ch: 7.0,
                pch: 7.0,
                mods: Modifiers::NONE,
                focus: None,
                shapes: Vec::new(),
            };
            h.frame(vec![]);
            h.frame(vec![]);
            h
        }

        fn frame(&mut self, events: Vec<egui::Event>) -> Output {
            self.time += 1.0 / 60.0;
            let mut events = events;
            events.insert(0, egui::Event::ModifiersChanged(self.mods));
            let raw = egui::RawInput {
                screen_rect: Some(self.screen),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            self.thumbs.upload(&self.ctx);
            let mut out = Output::default();
            let (mut ch, mut pch) = (self.ch, self.pch);
            let (screen, graph, subs, focus) = (self.screen, &self.graph, &self.subs, self.focus);
            let canvas = &mut self.canvas;
            let mut full = self.ctx.run_ui(raw, |ui| {
                if let Some(id) = focus {
                    ui.memory_mut(|m| m.request_focus(id));
                }
                ch = theme::char_width(ui);
                let port_font = FontId::new(theme::FONT_SIZE - 1.0, FontFamily::Monospace);
                pch = ui.ctx().fonts_mut(|f| f.glyph_width(&port_font, 'M'));
                let mut check = |_: usize, _: usize, _: usize, _: usize| Ok(());
                let tip = |_: usize| None;
                out = canvas.show(ui, screen, graph, subs, None, &mut check, &tip);
            });
            // No renderer takes the fonts' textures here.
            full.textures_delta.clear();
            self.shapes = full.shapes;
            (self.ch, self.pch) = (ch, pch);
            out
        }

        /// A primary click at `at` with `mods` held, over three frames:
        /// the release frame's output.
        fn click_with(&mut self, at: Pos2, mods: Modifiers) -> Output {
            self.mods = mods;
            self.frame(vec![egui::Event::PointerMoved(at)]);
            let mut out = Output::default();
            for pressed in [true, false] {
                out = self.frame(vec![
                    egui::Event::PointerMoved(at),
                    egui::Event::PointerButton {
                        pos: at,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: mods,
                    },
                ]);
            }
            self.mods = Modifiers::NONE;
            out
        }

        /// A key pressed with `mods`, in one frame.
        fn key_with(&mut self, key: Key, mods: Modifiers) -> Output {
            self.mods = mods;
            let out = self.frame(vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: mods,
            }]);
            self.mods = Modifiers::NONE;
            out
        }

        /// The screen point halfway along wire `ei`.
        fn wire_mid(&self, ei: usize) -> Pos2 {
            let e = &self.graph.edges[ei];
            let z = self.canvas.view.zoom;
            let r = |i: usize| {
                self.canvas
                    .view
                    .rect_to_screen(self.screen.min, self.rect(i))
            };
            let a = out_port(&self.graph.nodes[e.from], r(e.from), e.out, z);
            let b = in_port(&self.graph.nodes[e.to], r(e.to), e.input, z);
            let pts = wire_points(a, b, z);
            pts[pts.len() / 2]
        }

        /// The edge from node `from` to node `to`.
        fn edge(&self, from: &str, to: &str) -> usize {
            let (f, t) = (self.index(from), self.index(to));
            self.graph
                .edges
                .iter()
                .position(|e| e.from == f && e.to == t)
                .unwrap()
        }

        /// Whether the last frame painted a solid wire in `color`.
        fn painted_wire(&self, color: Color32) -> bool {
            self.shapes.iter().any(|c| {
                matches!(&c.shape, Shape::CubicBezier(b)
                    if b.stroke.color == egui::epaint::ColorMode::Solid(color))
            })
        }

        fn button(&mut self, at: Pos2, pressed: bool) -> Output {
            self.frame(vec![
                egui::Event::PointerMoved(at),
                egui::Event::PointerButton {
                    pos: at,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                },
            ])
        }

        /// Press at `from`, move to `to` in steps, release: the last output.
        fn drag(&mut self, from: Pos2, to: Pos2) -> Output {
            self.frame(vec![egui::Event::PointerMoved(from)]);
            self.button(from, true);
            for s in 1..=4 {
                let p = from + (to - from) * (s as f32 / 4.0);
                self.frame(vec![egui::Event::PointerMoved(p)]);
            }
            self.button(to, false)
        }

        fn index(&self, name: &str) -> usize {
            self.graph
                .nodes
                .iter()
                .position(|n| n.name == name)
                .unwrap()
        }

        /// Node `name`'s index and the screen rect of its thumbnail.
        fn thumb(&self, name: &str) -> (usize, Rect) {
            let i = self.index(name);
            let r = self
                .canvas
                .view
                .rect_to_screen(self.screen.min, self.rect(i));
            let z = self.canvas.view.zoom;
            (i, crate::thumbs::rect_for(&self.graph.nodes[i], r, z))
        }

        /// Node `i`'s canvas rect.
        fn rect(&self, i: usize) -> Rect {
            let mut positions = self.canvas.positions.clone();
            let rects = layout_with(
                &self.graph.nodes,
                &self.canvas.pins,
                &mut positions,
                self.ch,
                &|n| crate::thumbs::is_previewed(&self.ctx, n),
            );
            rects[i]
        }
    }

    const WIRED: &str = "let a = uv.x\nlet b = a * 0.5\nlet c = b + a\nout o = c\n";

    /// #206: Alt+click on a wire asks for exactly what Del on the selected
    /// wire does, and leaves no wire selected; a plain click only selects.
    #[test]
    fn alt_click_on_a_wire_disconnects_it_as_del_does() {
        let mut h = Harness::new(WIRED);
        let ei = h.edge("a", "b");
        let at = h.wire_mid(ei);
        let want = remove_wire(&h.graph.nodes, &h.graph.edges[ei]);

        let out = h.click_with(at, Modifiers::NONE);
        assert_eq!(out.wire, None, "a plain click disconnects nothing");
        let picked = wire_key(&h.graph.nodes, &h.graph.edges[ei]);
        assert_eq!(h.canvas.wire_sel.as_ref(), Some(&picked), "it selects");
        h.canvas.keys = true;
        let del = h.key_with(Key::Delete, Modifiers::NONE);
        assert_eq!(del.wire, Some(want));

        let mut h = Harness::new(WIRED);
        let out = h.click_with(at, Modifiers::ALT);
        assert_eq!(out.wire, Some(want), "Alt+click is Del on the wire");
        assert_eq!(out.op, None);
        assert!(h.canvas.wire_sel.is_none(), "no wire left selected");
        assert!(h.canvas.selection.is_empty(), "no node picked");
    }

    /// #152, #215: an `out` node's eye toggles its export and its size
    /// readout opens the size editor, without picking the node; a preset or
    /// a typed size sets the size, Esc leaves it.
    #[test]
    fn out_eye_and_size_field() {
        let src = "let a = uv.x\n#[size(64, 32)]\nout wide = a\n#[export(false)]\nout debug = a\n";
        let mut h = Harness::new(src);
        let at = |h: &Harness, name: &str| {
            let i = h.index(name);
            let r = h.canvas.view.rect_to_screen(h.screen.min, h.rect(i));
            let n = &h.graph.nodes[i];
            let z = h.canvas.view.zoom;
            (
                n.stmt.unwrap(),
                eye_rect(n, r, z).unwrap(),
                size_rect(n, r, z).unwrap(),
            )
        };
        let readout = |h: &Harness, name: &str| {
            size_readout(h.graph.nodes[h.index(name)].out.as_ref().unwrap())
        };
        assert_eq!(readout(&h, "wide"), "64×32");
        assert_eq!(readout(&h, "debug"), "auto");
        // The whole name fits left of the readout.
        let i = h.index("debug");
        let r = h.canvas.view.rect_to_screen(h.screen.min, h.rect(i));
        let (_, _, size) = at(&h, "debug");
        let name_end = r.left() + (STRIPE + PAD) * 1.0 + "debug".len() as f32 * h.ch;
        assert!(name_end < size.left(), "{name_end} {size:?}");

        // The eye: exported → preview-only, and back.
        let (wide, eye, _) = at(&h, "wide");
        let out = h.click_with(eye.center(), Modifiers::NONE);
        assert_eq!(
            out.op,
            Some(NodeOp::Export {
                stmt: wide,
                on: false
            })
        );
        assert!(
            h.canvas.selection.is_empty(),
            "the eye does not pick the node"
        );
        let (debug, eye, _) = at(&h, "debug");
        let out = h.click_with(eye.center(), Modifiers::NONE);
        assert_eq!(
            out.op,
            Some(NodeOp::Export {
                stmt: debug,
                on: true
            })
        );

        // The readout opens the editor with the size in its field.
        let (_, _, size) = at(&h, "wide");
        let out = h.click_with(size.center(), Modifiers::NONE);
        assert_eq!(out.op, None);
        assert!(h.canvas.selection.is_empty());
        match &h.canvas.attr_edit {
            Some(AttrEdit::Size { buf, .. }) => assert_eq!(buf, "64x32"),
            _ => panic!("no size editor"),
        }
        // A typed size, on Enter.
        h.frame(vec![]);
        if let Some(AttrEdit::Size { buf, .. }) = h.canvas.attr_edit.as_mut() {
            *buf = "2048x1024".into();
        }
        let out = h.key_with(Key::Enter, Modifiers::NONE);
        assert_eq!(
            out.op,
            Some(NodeOp::Size {
                stmt: wide,
                size: Some((2048, 1024)),
            })
        );
        assert!(h.canvas.attr_edit.is_none(), "Enter closes it");
        // Empty is the bake size.
        h.click_with(size.center(), Modifiers::NONE);
        h.frame(vec![]);
        if let Some(AttrEdit::Size { buf, .. }) = h.canvas.attr_edit.as_mut() {
            buf.clear();
        }
        let out = h.key_with(Key::Enter, Modifiers::NONE);
        assert_eq!(
            out.op,
            Some(NodeOp::Size {
                stmt: wide,
                size: None
            })
        );
        // Esc: unchanged.
        h.click_with(size.center(), Modifiers::NONE);
        h.frame(vec![]);
        let out = h.key_with(Key::Escape, Modifiers::NONE);
        assert_eq!(out.op, None);
        assert!(h.canvas.attr_edit.is_none());
        // A typo does nothing on Enter, and the field stays open.
        h.click_with(size.center(), Modifiers::NONE);
        h.frame(vec![]);
        if let Some(AttrEdit::Size { buf, .. }) = h.canvas.attr_edit.as_mut() {
            *buf = "big".into();
        }
        let out = h.key_with(Key::Enter, Modifiers::NONE);
        assert_eq!(out.op, None);
    }

    /// #215: a preset in the size editor sets the size at a click.
    #[test]
    fn out_size_presets() {
        let mut h = Harness::new("let a = uv.x\nout o = a\n");
        let i = h.index("o");
        let r = h.canvas.view.rect_to_screen(h.screen.min, h.rect(i));
        let n = &h.graph.nodes[i];
        let stmt = n.stmt.unwrap();
        let size = size_rect(n, r, 1.0).unwrap();
        h.click_with(size.center(), Modifiers::NONE);
        h.frame(vec![]);
        // The `1024` preset's label, as the editor laid it out.
        let at = h
            .shapes
            .iter()
            .find_map(|c| match &c.shape {
                Shape::Text(t) if t.galley.text() == "1024" => Some(t.pos + t.galley.size() / 2.0),
                _ => None,
            })
            .expect("the 1024 preset is drawn");
        let out = h.click_with(at, Modifiers::NONE);
        assert_eq!(
            out.op,
            Some(NodeOp::Size {
                stmt,
                size: Some((1024, 1024)),
            })
        );
        assert!(h.canvas.attr_edit.is_none());
    }

    /// #206: with Alt held, the wire under the pointer is drawn in the
    /// error colour; without, it is not.
    #[test]
    fn holding_alt_paints_the_hovered_wire_red() {
        let mut h = Harness::new(WIRED);
        let at = h.wire_mid(h.edge("a", "b"));
        h.frame(vec![egui::Event::PointerMoved(at)]);
        h.frame(vec![]);
        assert!(!h.painted_wire(ERROR), "no Alt, no red wire");
        h.mods = Modifiers::ALT;
        h.frame(vec![]);
        assert!(h.painted_wire(ERROR), "Alt held over a wire");
        h.frame(vec![egui::Event::PointerMoved(pos2(990.0, 790.0))]);
        assert!(!h.painted_wire(ERROR), "Alt held away from every wire");
    }

    /// #167: Ctrl+A on the canvas selects every node and drops a selected
    /// wire; the selection is then what Del acts on.
    #[test]
    fn ctrl_a_selects_every_node() {
        let mut h = Harness::new(WIRED);
        h.canvas.keys = true;
        h.canvas.wire_sel = Some(wire_key(&h.graph.nodes, &h.graph.edges[0]));
        h.key_with(Key::A, Modifiers::COMMAND);
        let all: HashSet<NodeKey> = h.graph.nodes.iter().map(key).collect();
        assert_eq!(h.canvas.selection, all);
        assert!(h.canvas.wire_sel.is_none());
        let out = h.key_with(Key::Delete, Modifiers::NONE);
        let mut deleted = match out.op {
            Some(NodeOp::Delete(stmts)) => stmts,
            op => panic!("Del after Ctrl+A: {op:?}"),
        };
        deleted.sort();
        let mut stmts: Vec<usize> = h.graph.nodes.iter().filter_map(|n| n.stmt).collect();
        stmts.sort();
        assert_eq!(deleted, stmts, "every statement");
    }

    /// #167: the code pane, the command line or any focused text field
    /// keeps Ctrl+A, as do the code pane's INSERT mode and an open node
    /// editor (no canvas keys then).
    #[test]
    fn ctrl_a_leaves_a_focused_text_alone() {
        for (focus, keys) in [
            (Some(Id::unique("isoline-code")), true),
            (Some(Id::unique("isoline-cmdline")), true),
            (Some(Id::unique("some text field")), true),
            (None, false),
        ] {
            let mut h = Harness::new(WIRED);
            h.canvas.keys = keys;
            h.focus = focus;
            h.key_with(Key::A, Modifiers::COMMAND);
            assert!(h.canvas.selection.is_empty(), "{focus:?} keys={keys}");
        }
    }

    #[test]
    fn dragging_a_thumbnail_moves_its_node() {
        let mut h = Harness::new(GRAB);
        let (a, t) = h.thumb("a");
        assert!(crate::thumbs::is_previewed(&h.ctx, &h.graph.nodes[a]));
        let out = h.drag(t.center(), t.center() + vec2(60.0, 30.0));
        let k = key(&h.graph.nodes[a]);
        let moved: Vec<_> = out.place.iter().map(|(k, _, _)| k.clone()).collect();
        assert_eq!(moved, std::slice::from_ref(&k), "only a moves");
        assert!(h.canvas.selection.contains(&k), "and is selected");
    }

    #[test]
    fn dragging_a_selected_thumbnail_moves_the_selection() {
        let mut h = Harness::new(GRAB);
        let (a, t) = h.thumb("a");
        let b = h.index("b");
        let (ka, kb) = (key(&h.graph.nodes[a]), key(&h.graph.nodes[b]));
        h.canvas.selection = [ka.clone(), kb.clone()].into_iter().collect();
        let out = h.drag(t.center(), t.center() + vec2(60.0, 30.0));
        let moved: HashSet<_> = out.place.iter().map(|(k, _, _)| k.clone()).collect();
        assert!(moved.contains(&ka) && moved.contains(&kb), "{moved:?}");
    }

    #[test]
    fn a_click_on_a_thumbnail_selects_its_node() {
        let mut h = Harness::new(GRAB);
        let (a, t) = h.thumb("a");
        // A wiggle under the drag threshold is still a click.
        let out = h.drag(t.center(), t.center() + vec2(1.0, 1.0));
        assert!(out.place.is_empty(), "no move");
        let k = key(&h.graph.nodes[a]);
        assert_eq!(h.canvas.selection, [k].into_iter().collect());
        assert_eq!(out.select, h.graph.nodes[a].stmt);
    }

    #[test]
    fn dragging_empty_canvas_still_draws_a_box() {
        let mut h = Harness::new(GRAB);
        let (_, t) = h.thumb("a");
        let far = t.right_bottom() + vec2(150.0, 150.0);
        h.frame(vec![egui::Event::PointerMoved(far)]);
        h.button(far, true);
        for s in 1..=3 {
            let p = far + vec2(20.0 * s as f32, 20.0);
            h.frame(vec![egui::Event::PointerMoved(p)]);
        }
        assert!(matches!(h.canvas.drag, Some(Drag::Select { .. })));
        let out = h.button(far + vec2(60.0, 20.0), false);
        assert!(out.place.is_empty());
    }

    #[test]
    fn a_vec2_component_field_scrubs_and_the_rest_of_the_node_moves_it() {
        // #173: each component of a vec2 is a number field that scrubs, as
        // a float's does; only that component changes. A click types it. A
        // press on the node outside its fields still moves the node (#175).
        // An omitted vec2 argument shows its default in its fields.
        let mut h = Harness::new(
            "fn f(n: float, off: vec2 = vec2(0.5, 0.25)) -> float = n + off.x
let a = f(1.0)
out o = a
",
        );
        let a = h.index("a");
        let n = h.graph.nodes[a].clone();
        let k = (0..n.inputs.len())
            .find(|&k| {
                n.inputs
                    .get(k)
                    .and_then(widget_lit)
                    .is_some_and(|l| matches!(l, Lit::Vec(2, _)))
            })
            .unwrap_or_else(|| panic!("a vec2 field: {:?}", n.inputs));
        assert_eq!(fields(&n, k), [Some(0), Some(1)]);
        let part = |h: &Harness, j: usize| {
            let w = widget_rect(&n, h.rect(a), k, h.pch).unwrap();
            let w = h.canvas.view.rect_to_screen(h.screen.min, w);
            component_rects(w, 2, 1.0)[j].center()
        };
        // A drag on the y field scrubs y alone, and moves nothing.
        let at = part(&h, 1);
        h.frame(vec![egui::Event::PointerMoved(at)]);
        h.button(at, true);
        let mut lit = None;
        for s in 1..=4 {
            let out = h.frame(vec![egui::Event::PointerMoved(
                at + vec2(12.5 * s as f32, 0.0),
            )]);
            lit = out.literal.map(|c| c.text).or(lit);
        }
        let out = h.button(at + vec2(50.0, 0.0), false);
        assert!(out.place.is_empty(), "the node stays put");
        let lit = lit.expect("a scrub");
        assert!(lit.starts_with("vec2(0.5, 0."), "{lit}");
        assert_ne!(lit, "vec2(0.5, 0.25)");
        assert!(h.canvas.lit_type.is_none(), "a drag does not type");
        // A click on the x field types x alone.
        let at = part(&h, 0);
        h.drag(at, at);
        let ty = h.canvas.lit_type.as_ref().expect("a click types");
        assert_eq!((ty.part, ty.buf.as_str()), (Some(0), "0.5"));
        h.canvas.lit_type = None;
        // A press on the node's title, outside every field, moves it.
        let title = h
            .canvas
            .view
            .rect_to_screen(h.screen.min, h.rect(a))
            .left_top()
            + vec2(12.0, 8.0);
        let out = h.drag(title, title + vec2(50.0, 40.0));
        let moved: Vec<_> = out.place.iter().map(|(k, _, _)| k.clone()).collect();
        assert_eq!(moved, [key(&n)]);
        assert!(out.literal.is_none(), "the value is unchanged");
    }

    #[test]
    fn dragging_an_enum_field_moves_its_node() {
        // Click-only fields (enum, colour, path) leave drags to the canvas
        // already (#175): a drag on one moves the node.
        let mut h = Harness::new("let a = fbm(uv, freq=3)\nout o = a\n");
        let a = h.index("a");
        let n = h.graph.nodes[a].clone();
        let k = (0..n.inputs.len())
            .find(|&k| widget_choice(&n.inputs[k]).is_some())
            .expect("an enum field");
        let w = widget_rect(&n, h.rect(a), k, h.pch).unwrap();
        let at = h.canvas.view.rect_to_screen(h.screen.min, w).center();
        let out = h.drag(at, at + vec2(50.0, 40.0));
        let moved: Vec<_> = out.place.iter().map(|(k, _, _)| k.clone()).collect();
        assert_eq!(moved, [key(&n)]);
        assert!(h.canvas.choosing.is_none(), "the list stays shut");
    }
}
