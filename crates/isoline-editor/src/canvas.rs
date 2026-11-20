//! The node canvas: a pannable, zoomable field of node boxes joined by bezier
//! wires, styled as a "modern console" after n8n.
//!
//! The pure parts (the [`View`] transform, [`layout`], [`hit`], [`bounds`])
//! are separate from the egui drawing and input handling in [`Canvas::show`]
//! so later work (typed ports, per-port wiring, widgets, persisted positions)
//! can replace one piece at a time. Positions live in canvas units, where one
//! unit is one screen pixel at 100% zoom.
//!
//! A statement's position comes from its `#[pos(x, y)]` attribute when it has
//! one ([`pins`]); moving nodes asks the app to write those attributes
//! ([`Output::place`]). Other nodes are auto-laid-out and keep that position
//! for the session.

use std::collections::{HashMap, HashSet};

use egui::epaint::CubicBezierShape;
use egui::{
    Align2, Color32, CornerRadius, CursorIcon, FontFamily, FontId, Id, Mesh, Painter,
    PointerButton, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Ui, Vec2, pos2, vec2,
};
use isoline_lang::Compiled;
use isoline_lang::ast::{File, StmtKind};

use crate::graph::Node;
use crate::placement::{self, GRID};
use crate::theme::{
    self, ACCENT, CANVAS_BG, CANVAS_DOT, DIM, NODE_BORDER, NODE_FILL, OK, PORT, TEXT, WARNING, WIRE,
};

pub const MIN_ZOOM: f32 = 0.25;
pub const MAX_ZOOM: f32 = 2.0;
const NODE_H: f32 = 32.0;
const MIN_NODE_W: f32 = 96.0;
const PAD: f32 = 12.0;
const STRIPE: f32 = 3.0;
const RADIUS: f32 = 7.0;
pub const PORT_R: f32 = 4.5;
/// Horizontal space between auto-layout columns.
const COL_GAP: f32 = 72.0;
/// Vertical pitch of auto-layout rows (box, subtitle and a gap).
const ROW_PITCH: f32 = 72.0;
/// Margin around the nodes when fitting them in view (screen pixels).
const FIT_MARGIN: f32 = 48.0;

/// A wiring edit requested from the canvas (graph indices).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wire {
    /// Make node `from` the source input of node `to`.
    Connect { from: usize, to: usize },
    /// Replace references to `node` inside `inside` by `node`'s input.
    Bypass { node: usize, inside: usize },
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

/// Identifies a node across recompiles: its name plus its kind, since a `let`
/// and an `out` may share a name.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct NodeKey {
    pub name: String,
    pub kind: &'static str,
}

pub fn key(n: &Node) -> NodeKey {
    NodeKey {
        name: n.name.clone(),
        kind: n.kind.map_or("uv", StmtKind::keyword),
    }
}

/// Positions written in the source: every statement with a well-formed
/// `#[pos(x, y)]`.
pub fn pins(file: &File) -> HashMap<NodeKey, Pos2> {
    file.stmts
        .iter()
        .filter(|s| s.kind != StmtKind::Set)
        .filter_map(|s| {
            let (x, y) = placement::read_pos(s)?;
            let k = NodeKey {
                name: s.name.name.clone(),
                kind: s.kind.keyword(),
            };
            Some((k, pos2(x as f32, y as f32)))
        })
        .collect()
}

/// The statement a node key refers to.
pub fn stmt_of(file: &File, k: &NodeKey) -> Option<usize> {
    file.stmts.iter().position(|s| {
        s.kind != StmtKind::Set && s.name.name == k.name && s.kind.keyword() == k.kind
    })
}

/// Box size in canvas units; `ch` is the monospace advance at 100%.
pub fn node_size(n: &Node, ch: f32) -> Vec2 {
    let w = n.name.chars().count() as f32 * ch + 2.0 * PAD + STRIPE;
    vec2(w.max(MIN_NODE_W).ceil(), NODE_H)
}

/// Top-left corners from the layered auto-layout: one column per layer, as
/// wide as its widest node.
pub fn auto_layout(nodes: &[Node], ch: f32) -> Vec<Pos2> {
    let layers = nodes.iter().map(|n| n.layer + 1).max().unwrap_or(0);
    let mut width = vec![0.0f32; layers];
    for n in nodes {
        width[n.layer] = width[n.layer].max(node_size(n, ch).x);
    }
    let mut x = vec![0.0f32; layers];
    for l in 1..layers {
        x[l] = x[l - 1] + width[l - 1] + COL_GAP;
    }
    nodes
        .iter()
        .map(|n| pos2(x[n.layer], n.row as f32 * ROW_PITCH))
        .collect()
}

/// Canvas rectangles for `nodes`. Nodes pinned by `#[pos]` go there; nodes
/// with a stored session position keep it; the rest get their auto-layout
/// position (moved down past any node already there), which is then stored
/// so later recompiles keep it too.
pub fn layout(
    nodes: &[Node],
    pins: &HashMap<NodeKey, Pos2>,
    positions: &mut HashMap<NodeKey, Pos2>,
    ch: f32,
) -> Vec<Rect> {
    let auto = auto_layout(nodes, ch);
    let mut rects: Vec<Option<Rect>> = nodes
        .iter()
        .map(|n| {
            let k = key(n);
            pins.get(&k)
                .or_else(|| positions.get(&k))
                .map(|&p| Rect::from_min_size(p, node_size(n, ch)))
        })
        .collect();
    for (i, n) in nodes.iter().enumerate() {
        if rects[i].is_some() {
            continue;
        }
        let mut r = Rect::from_min_size(auto[i], node_size(n, ch));
        while rects.iter().flatten().any(|o| o.expand(8.0).intersects(r)) {
            r = r.translate(vec2(0.0, ROW_PITCH));
        }
        positions.insert(key(n), r.min);
        rects[i] = Some(r);
    }
    rects
        .into_iter()
        .map(|r| r.unwrap_or(Rect::NOTHING))
        .collect()
}

pub fn out_port(r: Rect) -> Pos2 {
    r.right_center()
}

pub fn in_port(r: Rect) -> Pos2 {
    r.left_center()
}

pub fn has_output(n: &Node) -> bool {
    n.kind != Some(StmtKind::Out)
}

pub fn has_input(n: &Node) -> bool {
    !n.deps.is_empty()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Output(usize),
    Input(usize),
    Body(usize),
}

impl Hit {
    pub fn node(self) -> usize {
        match self {
            Hit::Output(i) | Hit::Input(i) | Hit::Body(i) => i,
        }
    }
}

/// What is under canvas point `p`. Ports (within `slop` canvas units of their
/// centre) win over bodies; later nodes are drawn on top, so they win too.
pub fn hit(nodes: &[Node], rects: &[Rect], p: Pos2, slop: f32) -> Option<Hit> {
    let ports = nodes.iter().zip(rects).enumerate().rev();
    for (i, (n, &r)) in ports {
        if has_output(n) && out_port(r).distance(p) <= slop {
            return Some(Hit::Output(i));
        }
        if has_input(n) && in_port(r).distance(p) <= slop {
            return Some(Hit::Input(i));
        }
    }
    rects.iter().rposition(|r| r.contains(p)).map(Hit::Body)
}

/// The rectangle around every node (and the subtitles under them).
pub fn bounds(rects: &[Rect]) -> Option<Rect> {
    let mut it = rects.iter().filter(|r| r.is_positive());
    let first = *it.next()?;
    let b = it.fold(first, |a, r| a.union(*r));
    Some(b.with_max_y(b.max.y + 18.0))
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

enum Drag {
    Pan,
    /// Move these nodes by `delta` (canvas units) so far.
    Move {
        keys: Vec<NodeKey>,
        delta: Vec2,
    },
    Connect(usize),
    /// Box select, corners in canvas units.
    Select {
        from: Pos2,
        to: Pos2,
    },
}

/// What the user asked for this frame.
#[derive(Default)]
pub struct Output {
    /// Select this statement (jump the code cursor to it).
    pub select: Option<usize>,
    pub wire: Option<Wire>,
    /// Nodes moved to new grid-snapped positions, to write as `#[pos(x, y)]`
    /// in one edit.
    pub place: Vec<(NodeKey, i64, i64)>,
}

/// Canvas state kept for the session: the view and every node's position.
pub struct Canvas {
    pub view: View,
    /// Session positions: auto-layout results and nodes without a statement.
    positions: HashMap<NodeKey, Pos2>,
    /// `#[pos]` positions from the last text that parsed.
    pins: HashMap<NodeKey, Pos2>,
    parse_ok: bool,
    selection: HashSet<NodeKey>,
    /// Whether Shift was held at the last primary press.
    press_shift: bool,
    drag: Option<Drag>,
    /// The node the context menu was opened on.
    menu: Option<usize>,
    fit: bool,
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
            drag: None,
            menu: None,
            fit: true,
        }
    }
}

impl Canvas {
    /// Fit every node in view on the next frame.
    pub fn request_fit(&mut self) {
        self.fit = true;
    }

    /// Forget positions (another file was opened).
    pub fn reset(&mut self) {
        *self = Canvas::default();
    }

    /// Read node positions from a fresh compile of `text`. While the text has
    /// a parse error the last good positions are kept.
    pub fn sync(&mut self, text: &str, compiled: &Compiled) {
        self.parse_ok = !compiled.has_errors()
            || !isoline_lang::parser::parse(text)
                .diagnostics
                .iter()
                .any(|d| d.is_error());
        if self.parse_ok {
            self.pins = pins(&compiled.file);
        }
    }

    /// Whether the last synced text parsed (so `#[pos]` edits are safe).
    pub fn parse_ok(&self) -> bool {
        self.parse_ok
    }

    /// Draw `nodes` in `rect` and handle mouse input. `subtitles[i]` is shown
    /// under node `i`; `selected` is the statement under the code cursor.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        rect: Rect,
        nodes: &[Node],
        subtitles: &[String],
        selected: Option<usize>,
    ) -> Output {
        let mut out = Output::default();
        let ch = theme::char_width(ui);
        let origin = rect.min;
        let base = layout(nodes, &self.pins, &mut self.positions, ch);
        let mut rects = base.clone();
        if self.fit && rect.is_positive() {
            if let Some(b) = bounds(&rects) {
                self.view = View::fit(b, rect, FIT_MARGIN);
            }
            self.fit = false;
        }

        let resp = ui.interact(rect, Id::unique("isoline-canvas"), Sense::click_and_drag());
        let pointer = ui.ctx().pointer_latest_pos();
        let hit_at = |view: &View, s: Pos2, rects: &[Rect]| {
            hit(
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

        // Drags: middle button or empty space pans, Shift on empty space draws
        // a selection box, a body moves its node (or the whole selection when
        // it is selected), an output port starts a connection.
        // Shift as it was when the primary button went down: a quick click can
        // press and release Shift before the frame that sees the click runs.
        let press_shift = ui.input(|i| {
            i.events.iter().rev().find_map(|e| match e {
                egui::Event::PointerButton {
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers,
                    ..
                } => Some(modifiers.shift),
                _ => None,
            })
        });
        if let Some(s) = press_shift {
            self.press_shift = s;
        }
        let shift = self.press_shift || ui.input(|i| i.modifiers.shift);
        if resp.drag_started() {
            let press = ui.input(|i| i.pointer.press_origin()).or(pointer);
            let under = press.and_then(|p| hit_at(&self.view, p, &rects));
            self.drag = if resp.dragged_by(PointerButton::Middle) {
                Some(Drag::Pan)
            } else if resp.dragged_by(PointerButton::Primary) {
                Some(match under {
                    Some(Hit::Output(i)) => Drag::Connect(i),
                    Some(Hit::Body(i) | Hit::Input(i)) => {
                        out.select = nodes[i].stmt;
                        let k = key(&nodes[i]);
                        if !self.selection.contains(&k) {
                            if !shift {
                                self.selection.clear();
                            }
                            self.selection.insert(k);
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
                    None if shift => {
                        let at = self.view.to_canvas(origin, press.unwrap_or(origin));
                        Drag::Select { from: at, to: at }
                    }
                    None => Drag::Pan,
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
            for (i, n) in nodes.iter().enumerate() {
                if keys.contains(&key(n)) {
                    rects[i] = base[i].translate(*delta);
                }
            }
        }
        if resp.drag_stopped() {
            match self.drag.take() {
                Some(Drag::Connect(from)) => {
                    if let Some(Hit::Body(to) | Hit::Input(to) | Hit::Output(to)) =
                        pointer.and_then(|p| hit_at(&self.view, p, &rects))
                        && to != from
                        && from < nodes.len()
                    {
                        out.wire = Some(Wire::Connect { from, to });
                    }
                }
                Some(Drag::Move { keys, delta }) if delta != Vec2::ZERO => {
                    out.place = self.release_move(nodes, &base, &keys, delta);
                }
                Some(Drag::Select { from, to }) => {
                    let r = Rect::from_two_pos(from, to);
                    for (i, n) in nodes.iter().enumerate() {
                        if rects[i].intersects(r) {
                            self.selection.insert(key(n));
                        }
                    }
                }
                _ => {}
            }
        }

        let hover = if resp.hovered() || self.drag.is_some() {
            pointer
                .filter(|p| rect.contains(*p))
                .and_then(|p| hit_at(&self.view, p, &rects))
        } else {
            None
        };
        if resp.clicked() {
            match hover {
                Some(h) if shift => {
                    let k = key(&nodes[h.node()]);
                    if !self.selection.remove(&k) {
                        self.selection.insert(k);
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
        if resp.secondary_clicked() {
            self.menu = hover.map(Hit::node);
        }
        let icon = match (&self.drag, hover) {
            (Some(Drag::Pan | Drag::Move { .. }), _) => Some(CursorIcon::Grabbing),
            (Some(Drag::Connect(_) | Drag::Select { .. }), _) | (None, Some(Hit::Output(_))) => {
                Some(CursorIcon::Crosshair)
            }
            (None, Some(_)) => Some(CursorIcon::Grab),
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
        let is_sel = |i: usize| selected.is_some() && nodes[i].stmt == selected;
        let picked: Vec<bool> = nodes
            .iter()
            .map(|n| self.selection.contains(&key(n)))
            .collect();
        for hot_pass in [false, true] {
            for (j, n) in nodes.iter().enumerate() {
                for &d in &n.deps {
                    let hot = is_sel(j) || is_sel(d);
                    if hot != hot_pass {
                        continue;
                    }
                    let stroke = if hot {
                        Stroke::new(2.0, ACCENT)
                    } else {
                        Stroke::new(1.5, WIRE)
                    };
                    painter.add(wire_shape(
                        out_port(screen[d]),
                        in_port(screen[j]),
                        z,
                        stroke,
                    ));
                }
            }
        }
        let connecting = match self.drag {
            Some(Drag::Connect(i)) if i < nodes.len() => Some(i),
            _ => None,
        };
        if let (Some(i), Some(p)) = (connecting, pointer) {
            painter.add(wire_shape(
                out_port(screen[i]),
                p,
                z,
                Stroke::new(2.0, ACCENT),
            ));
        }
        let name_font = FontId::new(theme::FONT_SIZE * z, FontFamily::Monospace);
        let sub_font = FontId::new((theme::FONT_SIZE - 2.0) * z, FontFamily::Monospace);
        let radius = (RADIUS * z).round().clamp(1.0, 255.0) as u8;
        for (i, n) in nodes.iter().enumerate() {
            let r = screen[i];
            if !r.expand(40.0 * z).intersects(rect) {
                continue;
            }
            let hovered = hover.is_some_and(|h| h.node() == i);
            let drop = connecting.is_some_and(|f| f != i) && hovered;
            let accent = is_sel(i) || picked[i] || hovered || drop || connecting == Some(i);
            // The kind colour shows as a stripe along the left edge: paint the
            // whole box in it, then cover all but the stripe with the fill.
            painter.rect_filled(r, CornerRadius::same(radius), kind_color(n));
            painter.rect_filled(
                r.with_min_x(r.left() + (STRIPE * z).max(2.0)),
                CornerRadius {
                    nw: 0,
                    sw: 0,
                    ne: radius,
                    se: radius,
                },
                NODE_FILL,
            );
            painter.rect_stroke(
                r,
                CornerRadius::same(radius),
                match (picked[i], accent) {
                    (true, _) => Stroke::new(2.0, ACCENT),
                    (false, true) => Stroke::new(1.0, ACCENT),
                    (false, false) => Stroke::new(1.0, NODE_BORDER),
                },
                StrokeKind::Inside,
            );
            if z * theme::FONT_SIZE >= 4.0 {
                painter.text(
                    pos2(r.left() + (STRIPE + PAD) * z, r.center().y),
                    Align2::LEFT_CENTER,
                    &n.name,
                    name_font.clone(),
                    if is_sel(i) { ACCENT } else { TEXT },
                );
            }
            if z >= 0.5
                && let Some(s) = subtitles.get(i)
            {
                painter.text(
                    r.center_bottom() + vec2(0.0, 4.0 * z),
                    Align2::CENTER_TOP,
                    s,
                    sub_font.clone(),
                    DIM,
                );
            }
            let port_r = (PORT_R * z).max(2.0);
            let port = |at: Pos2, lit: bool| {
                painter.circle(
                    at,
                    port_r,
                    if lit { ACCENT } else { PORT },
                    Stroke::new(1.0, CANVAS_BG),
                );
            };
            if has_input(n) {
                port(in_port(r), hover == Some(Hit::Input(i)) || drop);
            }
            if has_output(n) {
                port(
                    out_port(r),
                    hover == Some(Hit::Output(i)) || connecting == Some(i),
                );
            }
        }
        if let Some(Drag::Select { from, to }) = self.drag {
            let r = Rect::from_two_pos(view.to_screen(origin, from), view.to_screen(origin, to));
            painter.rect(
                r,
                CornerRadius::ZERO,
                ACCENT.gamma_multiply(0.08),
                Stroke::new(1.0, ACCENT),
                StrokeKind::Inside,
            );
        }
        let mut info = format!("graph · {} nodes · {:.0}%", nodes.len(), z * 100.0);
        let n_picked = picked.iter().filter(|&&p| p).count();
        if n_picked > 0 {
            info += &format!(" · {n_picked} selected");
        }
        painter.text(
            rect.min + vec2(12.0, 8.0),
            Align2::LEFT_TOP,
            info,
            theme::mono(),
            DIM,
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
        let mut fit = false;
        resp.context_menu(|ui| {
            let Some(i) = menu else {
                if ui.button("fit view           f").clicked() {
                    fit = true;
                    ui.close();
                }
                return;
            };
            let n = &nodes[i];
            if let Some(s) = n.stmt
                && ui.button("go to definition").clicked()
            {
                out.select = Some(s);
                ui.close();
            }
            if n.stmt.is_some() {
                for &d in &n.deps {
                    let dep = &nodes[d];
                    if dep.kind.is_some() && ui.button(format!("bypass {}", dep.name)).clicked() {
                        out.wire = Some(Wire::Bypass { node: d, inside: i });
                        ui.close();
                    }
                }
            }
        });
        if fit {
            self.fit = true;
        }
        out
    }

    /// A finished move of `keys` by `delta`: snap each node to the grid. Nodes
    /// without a statement (`uv`) keep the new place for the session; the rest
    /// are returned for the app to write as `#[pos]`, unless they did not move.
    fn release_move(
        &mut self,
        nodes: &[Node],
        base: &[Rect],
        keys: &[NodeKey],
        delta: Vec2,
    ) -> Vec<(NodeKey, i64, i64)> {
        let mut place = Vec::new();
        for (i, n) in nodes.iter().enumerate() {
            let k = key(n);
            if !keys.contains(&k) {
                continue;
            }
            let p = base[i].min + delta;
            let (x, y) = (placement::snap(p.x), placement::snap(p.y));
            let snapped = pos2(x as f32, y as f32);
            if n.stmt.is_none() {
                self.positions.insert(k, snapped);
            } else if snapped != base[i].min {
                place.push((k, x, y));
            }
        }
        place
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

/// The colour stripe on a node's left edge.
pub fn kind_color(n: &Node) -> Color32 {
    match n.kind {
        Some(StmtKind::Param) => WARNING,
        Some(StmtKind::Out) => OK,
        None => DIM,
        _ => TEXT,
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
    use crate::graph;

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

    fn sample() -> Vec<Node> {
        let p = isoline_lang::parser::parse(
            "param k = 2\nlet a = fbm(uv, freq=k)\nlet b = a * 2\nout b = b\nout y = a",
        );
        graph::build(&p.file)
    }

    #[test]
    fn layout_and_hit_testing() {
        let nodes = sample();
        let mut pos = HashMap::new();
        let rects = layout(&nodes, &HashMap::new(), &mut pos, 8.0);
        assert_eq!(pos.len(), nodes.len(), "a let and an out may share a name");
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
        assert_eq!(
            hit(&nodes, &rects, out_port(rects[a]) + vec2(2.0, 1.0), slop),
            Some(Hit::Output(a))
        );
        assert_eq!(
            hit(&nodes, &rects, in_port(rects[a]), slop),
            Some(Hit::Input(a))
        );
        // `out` nodes have no output port and params no input port.
        assert_eq!(
            hit(&nodes, &rects, out_port(rects[out_b]), slop),
            Some(Hit::Body(out_b))
        );
        assert_eq!(
            hit(&nodes, &rects, in_port(rects[k]) - vec2(2.0, 0.0), slop),
            None
        );
        let b = bounds(&rects).unwrap();
        assert!(rects.iter().all(|r| b.contains_rect(*r)));
        assert_eq!(hit(&nodes, &rects, b.max + vec2(50.0, 50.0), slop), None);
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
        let nodes = graph::build(&p.file);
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
        let p = isoline_lang::parser::parse("#[pos(40, 60)]\nlet a = uv * 2\nlet b = 1\nout a = a");
        let nodes = graph::build(&p.file);
        let mut c = Canvas {
            pins: pins(&p.file),
            ..Canvas::default()
        };
        let base = layout(&nodes, &c.pins, &mut c.positions, 8.0);
        let keys: Vec<NodeKey> = nodes.iter().map(key).collect();
        let a = nodes.iter().position(|n| n.name == "a").unwrap();
        let uv = nodes.iter().position(|n| n.kind.is_none()).unwrap();
        // `a` snaps back onto its own grid point, so nothing is written for
        // it; `uv` is session-only; the others move to grid points.
        let place = c.release_move(&nodes, &base, &keys, vec2(-6.0, 9.0));
        assert!(place.iter().all(|(k, ..)| k != &keys[a] && k.kind != "uv"));
        assert!(place.iter().all(|(_, x, y)| x % 20 == 0 && y % 20 == 0));
        assert_eq!(place.len(), nodes.len() - 2);
        let want = base[uv].min + vec2(-6.0, 9.0);
        assert_eq!(
            c.positions[&keys[uv]],
            pos2(
                placement::snap(want.x) as f32,
                placement::snap(want.y) as f32
            )
        );
        let place = c.release_move(&nodes, &base, &keys[a..=a], vec2(31.0, 0.0));
        assert_eq!(place, [(keys[a].clone(), 80, 60)]);
    }

    #[test]
    fn sync_keeps_the_last_good_pins_through_parse_errors() {
        let compile = |t: &str| crate::doc::compile_at(t, 16);
        let good = "#[pos(20, 40)]\nlet a = 1\nout a = a";
        let mut c = Canvas::default();
        c.sync(good, &compile(good));
        assert!(c.parse_ok());
        let broken = "#[pos(60, 80)]\nlet a = (1\nout a = a";
        c.sync(broken, &compile(broken));
        assert!(!c.parse_ok());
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
}
