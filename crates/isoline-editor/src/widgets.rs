//! Inline widgets for literal block inputs (#12, docs/guides/editor.md).
//!
//! A block input bound to a literal is edited in place on its node, as in
//! ComfyUI:
//!
//! - **numbers** (`float` / `int` literals, negatives included): a drag-value.
//!   Dragging sideways scrubs it, in steps scaled to the value's magnitude
//!   when the drag started ([`quantum`]; ints step by 1); Shift makes the
//!   steps ten times finer.
//! - **`vec2(x, y)`** with number components: a box that is typed into
//!   (it does not scrub).
//! - **colours** (`#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`): a swatch that
//!   opens a colour picker. Picking rewrites the literal in its own form
//!   ([`Hex::write`]). Colour literals that are not a whole input binding
//!   (`gradient_map` stops, a colour param, a colour in an expression) get a
//!   swatch in the node's strip instead (#50).
//!
//! **Keyboard** (#86). A single click on a number or `vec2` widget focuses
//! it for typing with its text selected; a press that moves more than
//! [`CLICK_SLOP`] pixels is a drag instead ([`Press`]). Enter commits, Esc
//! cancels, Tab / Shift+Tab commit and move to the next / previous widget of
//! the node, then of the next node ([`tab_target`]); ↑ / ↓ nudge by one step
//! (Shift ×0.1, Ctrl ×10, [`nudged`]). Typed text is checked against the
//! input's kind ([`checked`]): an invalid value is shown inline and not
//! committed. Each commit is one undo step.
//!
//! Block inputs have no enum type, so there is no dropdown: the enum-valued
//! arguments of builtins (`basis=`, `mode=`) only appear inside expressions.
//! Any other binding (`vec2(…)`, a call) keeps its read-only text label.
//!
//! Every change rewrites the literal's span in the source ([`set_literal`])
//! and goes through the shared history; a whole drag is one undo step
//! ([`Run`]).

use crate::history::{History, Snapshot};

pub use isoline_edit::literal::*;

/// Below this zoom widgets are drawn as plain text and take no input.
pub const MIN_ZOOM: f32 = 0.6;

/// Screen pixels of drag per integer step (four times as many with Shift).
pub const INT_PX: f32 = 6.0;

/// The text of number literal `start` after a sideways drag of `dx` screen
/// pixels; `fine` (Shift) makes the steps ten times finer for floats and
/// four times slower for ints. `None` for a colour.
pub fn dragged(start: Lit, dx: f32, fine: bool) -> Option<String> {
    match start {
        Lit::Int(i) => {
            let px = if fine { INT_PX * 4.0 } else { INT_PX };
            Some((i + (dx / px).round() as i64).to_string())
        }
        Lit::Float(v) => {
            let q = quantum(v) / if fine { 10.0 } else { 1.0 };
            Some(format_float(v + dx as f64 * q, q))
        }
        Lit::Color(..) | Lit::Vec(..) => None,
    }
}

/// The text of number literal `lit` nudged by `steps` steps (#86, ↑ / ↓ on
/// a focused widget): a float steps by [`quantum`] of its value, an int by
/// 1; `scale` multiplies the step (Shift 0.1, Ctrl 10; an int never steps
/// by less than 1). `None` for a colour or `vec2`.
pub fn nudged(lit: Lit, steps: f64, scale: f64) -> Option<String> {
    match lit {
        Lit::Int(i) => {
            let step = scale.round().max(1.0) as i64;
            Some((i + steps as i64 * step).to_string())
        }
        Lit::Float(v) => {
            let q = quantum(v) * scale;
            Some(format_float(v + steps * q, q))
        }
        Lit::Color(..) | Lit::Vec(..) => None,
    }
}

/// The step multiplier of a nudge with these modifiers: Ctrl (Cmd on
/// macOS) 10, Shift 0.1, else 1.
pub fn nudge_scale(shift: bool, ctrl: bool) -> f64 {
    if ctrl {
        10.0
    } else if shift {
        0.1
    } else {
        1.0
    }
}

/// Screen pixels a press may move and still be a click (#86).
pub const CLICK_SLOP: f32 = 4.0;

/// A press on a number widget (#86): a click if it is released within
/// [`CLICK_SLOP`] of where it started, else a drag (a scrub) from the moment
/// it first goes further, even if it comes back.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Press {
    pub origin: egui::Pos2,
    dragging: bool,
}

impl Press {
    pub fn new(origin: egui::Pos2) -> Press {
        Press {
            origin,
            dragging: false,
        }
    }

    /// The pointer is at `to`; whether the press is now a drag.
    pub fn moved(&mut self, to: egui::Pos2) -> bool {
        self.dragging |= to.distance(self.origin) > CLICK_SLOP;
        self.dragging
    }

    /// Whether the press has become a drag.
    pub fn is_drag(&self) -> bool {
        self.dragging
    }

    /// Sideways screen pixels from the press to `to`, once it is a drag.
    pub fn dx(&self, to: egui::Pos2) -> f32 {
        if self.dragging {
            to.x - self.origin.x
        } else {
            0.0
        }
    }
}

/// The widget Tab (or Shift+Tab, `back`) moves to from `cur` (#86): the
/// next (previous) one in `order` (each node's widgets in order, then the
/// next node's), wrapping around. `None` when `order` has no other widget.
pub fn tab_target<T: PartialEq + Copy>(order: &[T], cur: T, back: bool) -> Option<T> {
    let n = order.len();
    let next = match (order.iter().position(|&t| t == cur), back) {
        (Some(i), false) => (i + 1) % n,
        (Some(i), true) => (i + n - 1) % n,
        (None, false) => 0,
        (None, true) => n.checked_sub(1)?,
    };
    order.get(next).copied().filter(|&t| t != cur)
}

/// Coalesces the edits of one gesture (a press-drag-release on a widget)
/// into one undo step, as the params pane does for its sliders: the step is
/// recorded at the gesture's first edit; later edits of the same input while
/// the pointer stays down join it. A label is "set mask.soft = 0.5" (#141):
/// the input is what comes before ` = `, and the step takes the newest
/// label, so it names the value the gesture ended on.
#[derive(Debug, Default)]
pub struct Run(Option<String>);

impl Run {
    /// An edit labelled `label` (e.g. "set mask.soft = 0.5"); `before` is
    /// the buffer just before it.
    pub fn edit(
        &mut self,
        history: &mut History,
        before: Snapshot,
        label: String,
        pointer_down: bool,
    ) {
        let input = label
            .split_once(" = ")
            .map_or(label.as_str(), |(k, _)| k)
            .to_string();
        if self.0.as_ref() == Some(&input) {
            history.relabel(label);
        } else {
            history.record(before, Some(label));
        }
        self.0 = pointer_down.then_some(input);
    }

    /// The pointer is up (or the buffer was replaced): the gesture is over.
    pub fn end(&mut self) {
        self.0 = None;
    }
}

/// Call inside an open menu (#58): Tab moves the keyboard focus through the
/// menu's own entries, and Enter or Space presses the focused one. Without
/// this, egui hands Tab focus to the first focusable widget of the frame,
/// which is under the menu. While the menu is open, the widgets under it
/// take no clicks: a click outside only closes the menu.
pub fn menu_keys(ui: &egui::Ui) {
    let layer = ui.layer_id();
    ui.ctx().memory_mut(|m| m.set_modal_layer(layer));
}

/// The groups of a menu whose entries come and go (#163): [`Groups::group`]
/// starts a group, and its separator is drawn only when the group's first
/// entry is, after an entry of an earlier group. So a menu never starts or
/// ends with a separator, or shows two in a row.
#[derive(Debug, Default)]
pub struct Groups {
    drawn: bool,
    pending: bool,
}

impl Groups {
    /// A new group starts: the next entry gets a separator above it.
    pub fn group(&mut self) {
        self.pending = self.drawn;
    }

    /// An entry is drawn next: whether a separator goes above it.
    pub fn entry(&mut self) -> bool {
        self.drawn = true;
        std::mem::take(&mut self.pending)
    }

    /// A menu entry, with its group's separator when due.
    pub fn button(
        &mut self,
        ui: &mut egui::Ui,
        text: impl Into<egui::WidgetText>,
    ) -> egui::Response {
        self.add(ui, egui::Button::new(text))
    }

    /// Any widget as a menu entry, with its group's separator when due.
    pub fn add(&mut self, ui: &mut egui::Ui, w: impl egui::Widget) -> egui::Response {
        if self.entry() {
            ui.separator();
        }
        ui.add(w)
    }

    /// [`Groups::add`], enabled or not.
    pub fn add_enabled(
        &mut self,
        ui: &mut egui::Ui,
        enabled: bool,
        w: impl egui::Widget,
    ) -> egui::Response {
        if self.entry() {
            ui.separator();
        }
        ui.add_enabled(enabled, w)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use isoline_lang::ast::StmtKind;

    fn example() -> String {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples");
        std::fs::read_to_string(format!("{dir}/bricks_blocks.isoline")).unwrap()
    }

    fn compiled(src: &str) -> isoline_lang::Compiled {
        crate::doc::compile_at(src, 16)
    }

    /// Compiles without errors and `fmt` leaves it unchanged.
    fn clean(text: &str) {
        let c = compiled(text);
        assert!(!c.has_errors(), "{text}\n{:?}", c.diagnostics);
        assert_eq!(isoline_lang::fmt::format(text).unwrap(), text);
    }

    #[test]
    fn menu_groups_never_leave_a_stray_separator() {
        // Each entry: Some(true) a separator above it, else none; `group`
        // marks a group start.
        fn run(ops: &str) -> String {
            let mut g = Groups::default();
            let mut out = String::new();
            for c in ops.chars() {
                match c {
                    '|' => g.group(),
                    _ => {
                        if g.entry() {
                            out.push('-');
                        }
                        out.push(c);
                    }
                }
            }
            out
        }
        assert_eq!(run("ab|c"), "ab-c");
        assert_eq!(run("|ab|c|"), "ab-c", "no leading or trailing separator");
        assert_eq!(run("a||b"), "a-b", "no doubled separator");
        assert_eq!(run("a|||"), "a", "empty groups at the end");
        assert_eq!(run("|||"), "");
        assert_eq!(run("a|b|c"), "a-b-c");
    }

    #[test]
    fn drags_step_by_magnitude() {
        assert!((quantum(0.004) - 1e-5).abs() < 1e-15);
        assert!((quantum(0.5) - 1e-3).abs() < 1e-15);
        assert!((quantum(3.0) - 0.01).abs() < 1e-12);
        let f = |v, dx, fine| dragged(Lit::Float(v), dx, fine).unwrap();
        assert_eq!(f(0.004, 0.0, false), "0.004");
        assert_eq!(f(0.004, 100.0, false), "0.005");
        assert_eq!(f(0.004, 30.0, false), "0.0043");
        assert_eq!(f(0.004, 30.0, true), "0.00403");
        assert_eq!(f(0.004, 35.0, true), "0.004035");
        assert_eq!(f(0.5, 100.0, false), "0.6");
        assert_eq!(f(0.5, -600.0, false), "-0.1");
        assert_eq!(f(-0.5, 500.0, false), "0.0");
        assert_eq!(f(3.0, 1.0, false), "3.01");
        assert_eq!(f(0.0, 7.0, false), "0.07");
        let i = |v, dx, fine| dragged(Lit::Int(v), dx, fine).unwrap();
        assert_eq!(i(8, 0.0, false), "8");
        assert_eq!(i(8, INT_PX * 3.0, false), "11");
        assert_eq!(i(8, INT_PX * 3.0, true), "9");
        assert_eq!(i(2, -INT_PX * 5.0, false), "-3");
        assert_eq!(dragged(Lit::Color(Hex::default()), 10.0, false), None);
    }

    /// The block statement called `name` in `text`.
    fn block(text: &str, name: &str) -> usize {
        let c = compiled(text);
        c.file
            .stmts
            .iter()
            .position(|s| s.name.name == name && s.kind == StmtKind::Block)
            .unwrap()
    }

    #[test]
    fn nudges_step_like_a_drag() {
        let f = |v, steps, scale| nudged(Lit::Float(v), steps, scale).unwrap();
        assert_eq!(f(0.5, 1.0, 1.0), "0.501");
        assert_eq!(f(0.5, -1.0, 1.0), "0.499");
        assert_eq!(f(0.5, 1.0, 0.1), "0.5001");
        assert_eq!(f(0.5, 1.0, 10.0), "0.51");
        assert_eq!(f(3.0, 1.0, 1.0), "3.01");
        assert_eq!(f(0.0, -1.0, 1.0), "-0.01");
        let i = |v, steps, scale| nudged(Lit::Int(v), steps, scale).unwrap();
        assert_eq!(i(8, 1.0, 1.0), "9");
        assert_eq!(i(8, -1.0, 10.0), "-2");
        assert_eq!(i(8, 1.0, 0.1), "9", "an int steps by at least 1");
        assert_eq!(nudged(Lit::vector(&[0.0; 2]), 1.0, 1.0), None);
        assert_eq!(nudged(Lit::Color(Hex::default()), 1.0, 1.0), None);
        assert_eq!(nudge_scale(false, false), 1.0);
        assert_eq!(nudge_scale(true, false), 0.1);
        assert_eq!(nudge_scale(true, true), 10.0);
    }

    #[test]
    fn a_press_is_a_click_until_it_moves_past_the_slop() {
        let o = egui::pos2(100.0, 50.0);
        let mut p = Press::new(o);
        assert!(!p.moved(o));
        assert!(!p.moved(o + egui::vec2(CLICK_SLOP, 0.0)));
        assert!(!p.moved(o + egui::vec2(2.0, -2.0)));
        assert!(!p.is_drag(), "a release now is a click");
        assert_eq!(p.dx(o + egui::vec2(3.0, 0.0)), 0.0, "a click never scrubs");
        assert!(p.moved(o + egui::vec2(CLICK_SLOP + 0.5, 0.0)));
        // Back near the start, it stays a drag, scrubbing from the press.
        assert!(p.moved(o + egui::vec2(1.0, 0.0)));
        assert!(p.is_drag());
        assert_eq!(p.dx(o + egui::vec2(-12.0, 30.0)), -12.0);
        // A vertical move counts too.
        let mut p = Press::new(o);
        assert!(p.moved(o + egui::vec2(0.0, CLICK_SLOP + 1.0)));
    }

    #[test]
    fn tab_moves_through_a_node_then_the_next() {
        // (node, widget) in order.
        let order = [(0, 0), (0, 2), (3, 1), (4, 0)];
        assert_eq!(tab_target(&order, (0, 0), false), Some((0, 2)));
        assert_eq!(tab_target(&order, (0, 2), false), Some((3, 1)));
        assert_eq!(tab_target(&order, (4, 0), false), Some((0, 0)), "wraps");
        assert_eq!(tab_target(&order, (0, 0), true), Some((4, 0)), "wraps back");
        assert_eq!(tab_target(&order, (3, 1), true), Some((0, 2)));
        // A widget no longer listed starts from the ends.
        assert_eq!(tab_target(&order, (9, 9), false), Some((0, 0)));
        assert_eq!(tab_target(&order, (9, 9), true), Some((4, 0)));
        // Alone, or with nothing, Tab goes nowhere.
        assert_eq!(tab_target(&[(1, 1)], (1, 1), false), None);
        assert_eq!(tab_target::<(usize, usize)>(&[], (1, 1), true), None);
    }

    #[test]
    fn a_drag_is_one_undo_step() {
        let mut h = History::default();
        let mut run = Run::default();
        let snap = |t: &str| Snapshot {
            text: t.into(),
            cursor: 0,
        };
        let label = || "set mask.soft = 0.1".to_string();
        // Five edits during one press-drag-release.
        let mut text = "soft = 0.004".to_string();
        for v in ["0.0041", "0.0042", "0.0043", "0.0044", "0.0045"] {
            let before = snap(&text);
            text = format!("soft = {v}");
            run.edit(&mut h, before, format!("set mask.soft = {v}"), true);
        }
        // The release frame: one last edit, pointer up.
        let before = snap(&text);
        text = "soft = 0.005".into();
        run.edit(&mut h, before, "set mask.soft = 0.005".into(), false);
        let r = h.undo(snap(&text)).unwrap();
        assert_eq!(r.state.text, "soft = 0.004");
        // The step names the value the drag ended on (#141).
        assert_eq!(r.label.as_deref(), Some("set mask.soft = 0.005"));
        assert!(!h.can_undo(), "the whole drag is one step");
        // A second drag is a second step.
        let mut h = History::default();
        let mut run = Run::default();
        run.edit(&mut h, snap("a"), label(), true);
        run.end();
        run.edit(&mut h, snap("b"), label(), true);
        assert_eq!(h.undo(snap("c")).unwrap().state.text, "b");
        assert_eq!(h.undo(snap("b")).unwrap().state.text, "a");
        // Another input in the same gesture starts its own step.
        let mut h = History::default();
        let mut run = Run::default();
        run.edit(&mut h, snap("a"), label(), true);
        run.edit(&mut h, snap("b"), "set shape.gap = 2".into(), true);
        assert_eq!(
            h.undo(snap("c")).unwrap().label.as_deref(),
            Some("set shape.gap = 2")
        );
    }

    #[test]
    fn dragged_text_compiles_and_stays_fmt_clean() {
        let t = example();
        let file = compiled(&t).file;
        let mask = block(&t, "mask");
        for dx in [-900.0, -37.0, 0.0, 12.0, 250.0] {
            for fine in [false, true] {
                let lit = dragged(Lit::Float(0.004), dx, fine).unwrap();
                let out = set_literal(&t, &file, mask, 1, &lit).unwrap();
                clean(&out);
            }
        }
    }
}
