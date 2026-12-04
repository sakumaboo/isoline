//! The add-node palette (#13, docs/guides/editor.md): a fuzzy-search popup
//! listing every builtin from the catalogue, grouped by its category, plus
//! "empty block" and the file's own `fn`s under "functions" (#68).
//!
//! It opens from the `+` on an output port, from an output's wire dropped on
//! empty canvas (#86), or with a double-click or Tab on empty canvas. Opened
//! from a port, it lists only the entries with an input that takes the
//! port's type ([`Entry::takes`]). Choosing an entry inserts a statement with default inputs at
//! the cursor's canvas position, as `#[pos(x, y)]` snapped to the grid
//! ([`insert`]):
//!
//! - a builtin becomes `let fbm_1 = fbm(uv)`: required inputs (and a
//!   leading `uv`) positionally; inputs with a default are left out (#142),
//!   so the node shows them dimmed, as setting one back to its default does;
//! - "empty block" becomes `block node(v: float = 0.0) -> o: float { v }`;
//! - a `fn` becomes `let ring_1 = ring(uv, 0.5)`: required arguments
//!   positionally, with a placeholder of their type, after the `fn` itself
//!   (docs/reference/language.md);
//! - "param int" / "param float" become `param count: int = 4 in 1..16` /
//!   `param amount: float = 0.5 in 0.0..1.0`; "param vec2" / "vec3" / "vec4" /
//!   "color" become `param offset: vec2 = vec2(0.0, 0.0) in -1.0..1.0`, …,
//!   `param tint: color = #ffffff` (#50); all go
//!   after the last param (#47);
//! - "out" becomes `out output = uv.x`, or `out output = SOURCE` when opened
//!   from an output port, at the end of the file (#47);
//! - "expression" and the arithmetic presets under it (`add`, `subtract`,
//!   `multiply`, `divide`, `mod`, `negate`, `min`, `max`, `mix`) become
//!   `let add = 0.0 + 0.0`-style text with `0.0` placeholders, so it
//!   compiles; opened from a port, the first placeholder is the source
//!   (#85, [`crate::args::PRESETS`]). The app then opens the node editor on
//!   it.
//!
//! A query that is a formula (`(_ + 7) / 4`, `*3+2`) puts a quick-expression
//! entry on top, with its live check; see [`crate::quick`] (#87).
//!
//! Started from an output port, the new node's first input that takes the
//! port is wired from it: each input is tried in turn and the first one the
//! checker accepts wins, as for wiring (#11, [`crate::ports`]). The text goes
//! just after the source's statement (or at the end of the file), so
//! define-before-use holds, and the node gets a fresh name derived from the
//! builtin ([`unique_name`]).

use egui::{Event, Id, Key, Modifiers, Pos2, Rect, Sense, Stroke, Ui, vec2};
use isoline_core::Type;

use crate::theme::{ACCENT, DIM, ERROR, PANEL, TEXT};

pub use isoline_edit::palette::*;

// ---- the popup --------------------------------------------------------------

/// The top-left corner of a popup of `size` opened at `anchor`: there,
/// moved only as far as it must to fit inside `clip` (to its top-left when
/// it is larger).
pub fn place(anchor: Pos2, size: egui::Vec2, clip: Rect) -> Pos2 {
    let max = (clip.max - size).max(clip.min);
    anchor.clamp(clip.min, max)
}

/// The open palette.
pub struct State {
    pub query: String,
    /// Index into the current matches.
    pub selected: usize,
    /// Where the popup's top-left corner goes (screen).
    pub anchor: Pos2,
    /// Where the node goes (canvas units, not yet snapped).
    pub at: Pos2,
    /// The output port it was opened from: `(node, output)`.
    pub from: Option<(usize, usize)>,
    /// That port's type: only entries with an input taking it are listed
    /// (#86). `None` for an untyped port. Opened on an input, its type.
    pub from_ty: Option<Type>,
    /// The input it was opened on (#97): it lists the implicit values that
    /// input takes, and the one chosen is wired into it.
    pub into: Option<Target>,
    /// Opened this frame.
    pub fresh: bool,
    /// The live check of the query as a quick expression (#87), computed by
    /// the canvas when the query changes ([`crate::quick::preview`]).
    pub quick: Option<crate::quick::Preview>,
    /// The selection moved by key: scroll it into view.
    scroll: bool,
    /// Keyboard input held back from an earlier frame ([`hold_keys`]).
    held: Vec<Event>,
    /// The popup's size as drawn, the largest so far: what keeps it inside
    /// the window (#142), so it moves only as far as it must and stays put
    /// while the list shrinks under a query.
    size: Option<egui::Vec2>,
}

impl State {
    pub fn new(anchor: Pos2, at: Pos2, from: Option<(usize, usize)>) -> State {
        State {
            query: String::new(),
            selected: 0,
            anchor,
            at,
            from,
            from_ty: None,
            into: None,
            fresh: true,
            quick: None,
            scroll: false,
            held: Vec::new(),
            size: None,
        }
    }
}

/// The input a palette was opened on (#97).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Target {
    pub node: usize,
    pub input: usize,
    /// The node's top-left corner (canvas units), for the new node's offset.
    pub corner: Pos2,
}

impl State {
    /// The rows listed: [`visible`], or [`visible_into`] on an input.
    pub fn matches(&self, items: &[Item]) -> Vec<usize> {
        match self.into {
            Some(_) => visible_into(items, &self.query, self.from_ty),
            None => visible(items, &self.query, self.from.map(|_| self.from_ty)),
        }
    }

    /// The query as [`pick`] reads it: on an input there is no quick
    /// expression (#97), so none.
    fn pick_query(&self) -> &str {
        if self.into.is_some() { "" } else { &self.query }
    }
}

/// What the popup asks for.
pub enum Action {
    Stay,
    Close,
    /// Insert this item (an index into `items`).
    Choose(usize),
    /// Insert this quick expression (#87, [`crate::quick::insert`]).
    Quick(String),
}

/// Whether row 0 is the quick-expression entry: the query is one (#87),
/// other than a lone operator symbol, which lists its operator nodes first
/// (#166).
pub fn quick_row(query: &str) -> bool {
    crate::quick::is_expr(query) && operator(query).is_empty()
}

/// What Enter (or a click) on row `selected` does. With a quick-expression
/// query row 0 is its entry, inserted only when its live check passed:
/// while the query doesn't compile Enter does nothing (#87). The other rows
/// are `matches`; with no row there, the palette closes.
pub fn pick(
    query: &str,
    quick: Option<&crate::quick::Preview>,
    selected: usize,
    matches: &[usize],
) -> Action {
    let extra = usize::from(quick_row(query));
    if extra == 1 && selected == 0 {
        let ok = quick.is_some_and(|p| p.query == query && p.result.is_ok());
        return if ok {
            Action::Quick(query.to_string())
        } else {
            Action::Stay
        };
    }
    matches
        .get(selected.wrapping_sub(extra))
        .map_or(Action::Close, |&i| Action::Choose(i))
}

const WIDTH: f32 = 360.0;
const LIST_H: f32 = 300.0;

/// Show the popup, keeping it inside `clip` (screen).
/// Whether `e` is keyboard input (text or a key press).
fn is_keyboard(e: &Event) -> bool {
    matches!(e, Event::Text(_) | Event::Key { .. })
}

/// A key the list handles itself: arrows, Enter, Escape.
fn is_list_key(e: &Event) -> bool {
    matches!(
        e,
        Event::Key {
            key: Key::ArrowDown | Key::ArrowUp | Key::Enter | Key::Escape,
            pressed: true,
            ..
        }
    )
}

/// Takes out of `events` the keyboard input that must wait a frame, so keys
/// act in the order they were typed: on the frame the palette opens (its
/// text field is not focused yet) all of it; otherwise, when text comes
/// before a list key in one frame (`fbm` then Enter), that key and the
/// keyboard input after it, so the query is updated before Enter picks.
/// Pointer events stay where they are.
pub fn hold_keys(events: &mut Vec<Event>, fresh: bool) -> Vec<Event> {
    let from = if fresh {
        0
    } else {
        match events.iter().position(is_list_key) {
            Some(n) if events[..n].iter().any(|e| matches!(e, Event::Text(_))) => n,
            _ => return Vec::new(),
        }
    };
    let mut held = Vec::new();
    let mut k = from;
    while k < events.len() {
        if is_keyboard(&events[k]) {
            held.push(events.remove(k));
        } else {
            k += 1;
        }
    }
    held
}

/// The list selection after ↑ / ↓ (#58), kept inside a list of `len` rows.
/// The keys move on from wherever the selection is, a hovered row included.
pub fn step(selected: usize, len: usize, down: bool, up: bool) -> usize {
    let mut s = selected;
    if down {
        s += 1;
    }
    if up {
        s = s.saturating_sub(1);
    }
    s.min(len.saturating_sub(1))
}

/// The list selection after drawing `row` (#58): hovering a row selects it,
/// so the pointer and ↑ / ↓ share one highlight. Only a pointer that moved
/// this frame counts, so a list scrolled under a resting pointer (by the
/// keys or the wheel) keeps the keys' selection.
pub fn hover(selected: usize, row: usize, hovered: bool, moved: bool) -> usize {
    if hovered && moved { row } else { selected }
}

/// The quick-expression entry's note: `→ float`, or the first diagnostic.
fn quick_note(state: &State) -> (String, egui::Color32) {
    match state.quick.as_ref().filter(|p| p.query == state.query) {
        Some(crate::quick::Preview {
            result: Ok((_, ty)),
            ..
        }) => (format!("→ {ty}"), DIM),
        Some(crate::quick::Preview { result: Err(e), .. }) => (e.clone(), ERROR),
        None => ("…".into(), DIM),
    }
}

pub fn show(ui: &Ui, state: &mut State, items: &[Item], clip: Rect) -> Action {
    // Input held back last frame goes first, then this frame's.
    let ctx = ui.ctx();
    let mut held = std::mem::take(&mut state.held);
    let fresh_now = state.fresh;
    state.held = ctx.input_mut(|i| {
        held.append(&mut i.events);
        i.events = held;
        hold_keys(&mut i.events, fresh_now)
    });
    if !state.held.is_empty() {
        ctx.request_repaint();
    }
    let matches = state.matches(items);
    let extra = usize::from(quick_row(state.pick_query()));
    // Keys first, before the text field sees them.
    let (down, up, enter, esc) = ui.ctx().input_mut(|i| {
        (
            i.consume_key(Modifiers::NONE, Key::ArrowDown),
            i.consume_key(Modifiers::NONE, Key::ArrowUp),
            i.consume_key(Modifiers::NONE, Key::Enter),
            i.consume_key(Modifiers::NONE, Key::Escape),
        )
    });
    if esc {
        return Action::Close;
    }
    state.selected = step(state.selected, matches.len() + extra, down, up);
    state.scroll |= down || up;
    let moved = ctx.input(|i| i.pointer.delta() != egui::Vec2::ZERO);
    if enter {
        match pick(
            state.pick_query(),
            state.quick.as_ref(),
            state.selected,
            &matches,
        ) {
            // A quick expression that doesn't compile: Enter does nothing.
            Action::Stay => {}
            a => return a,
        }
    }
    // The whole popup opens at the cursor (#142), moved only as far as it
    // must to stay inside the window: by its size as drawn (the last time it
    // was open, before its first frame).
    let id = Id::unique("isoline-add-node");
    let size = state
        .size
        .or_else(|| ctx.memory(|m| m.area_rect(id)).map(|r| r.size()))
        .unwrap_or(vec2(WIDTH + 18.0, LIST_H + 100.0));
    let pos = place(state.anchor, size, clip);
    let mut action = Action::Stay;
    let area = egui::Area::new(id)
        .order(egui::Order::Foreground)
        .fixed_pos(pos)
        .show(ui.ctx(), |ui| {
            egui::Frame::NONE
                .fill(PANEL)
                .stroke(Stroke::new(1.0, ACCENT))
                .inner_margin(crate::theme::margin(crate::theme::PAD_POPUP))
                .show(ui, |ui| {
                    ui.set_width(WIDTH);
                    ui.horizontal(|ui| {
                        ui.colored_label(ACCENT, "+");
                        let before = state.query.clone();
                        let r = ui.add(
                            egui::TextEdit::singleline(&mut state.query)
                                .frame(egui::Frame::NONE)
                                .hint_text(if state.into.is_some() {
                                    "a node of its own, wired into this input"
                                } else if state.from.is_some() {
                                    "add a node wired from this port, or type _ * 2"
                                } else {
                                    "add a node, or type an expression"
                                })
                                .desired_width(f32::INFINITY),
                        );
                        if state.fresh || !r.has_focus() {
                            r.request_focus();
                        }
                        if state.query != before {
                            state.selected = 0;
                        }
                    });
                    crate::theme::rule(ui);
                    let matches = state.matches(items);
                    let extra = usize::from(quick_row(state.pick_query()));
                    if matches.is_empty() && extra == 0 {
                        ui.colored_label(DIM, "no match");
                    }
                    let grouped = state.query.trim().is_empty();
                    // Whole rows, so the last visible entry is never cut
                    // in half (#156).
                    let pitch = crate::theme::row_height(ui) + ui.spacing().item_spacing.y;
                    egui::ScrollArea::vertical()
                        .max_height((LIST_H / pitch).floor() * pitch)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            let mut group = "";
                            let mut hovered_row = None;
                            // The quick expression's entry, with its live
                            // check (#87).
                            if extra == 1 {
                                let sel = state.selected == 0;
                                let (note, color) = quick_note(state);
                                let slot = crate::theme::row_slot(ui);
                                let r = ui
                                    .horizontal(|ui| {
                                        let r = ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(format!(
                                                    "{}expression: {}",
                                                    if sel { "▸ " } else { "  " },
                                                    state.query.trim()
                                                ))
                                                .color(if sel { ACCENT } else { TEXT }),
                                            )
                                            .sense(Sense::click()),
                                        );
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(note).color(color),
                                            )
                                            .truncate(),
                                        );
                                        r
                                    })
                                    .inner;
                                if sel {
                                    crate::theme::highlight_row(ui, slot, r.rect, true);
                                }
                                if r.clicked()
                                    && let a @ Action::Quick(_) =
                                        pick(&state.query, state.quick.as_ref(), 0, &matches)
                                {
                                    action = a;
                                }
                                if r.hovered() {
                                    hovered_row = Some(0);
                                }
                                if sel && std::mem::take(&mut state.scroll) {
                                    r.scroll_to_me(None);
                                }
                            }
                            for (row, &i) in matches.iter().enumerate() {
                                let row = row + extra;
                                let it = &items[i];
                                if grouped && it.group != group {
                                    group = it.group;
                                    ui.colored_label(DIM, format!("── {group}"));
                                }
                                let sel = row == state.selected;
                                let tag = if grouped { "" } else { it.group };
                                let text = format!(
                                    "{}{:<22}{tag}",
                                    if sel { "▸ " } else { "  " },
                                    it.name
                                );
                                let slot = crate::theme::row_slot(ui);
                                let r = ui.add(
                                    egui::Label::new(egui::RichText::new(text).color(if sel {
                                        ACCENT
                                    } else {
                                        TEXT
                                    }))
                                    .sense(Sense::click()),
                                );
                                // The full-width row highlight (#163).
                                if sel {
                                    crate::theme::highlight_row(ui, slot, r.rect, true);
                                }
                                if r.clicked() {
                                    action = Action::Choose(i);
                                }
                                if r.hovered() {
                                    hovered_row = Some(row);
                                    // The signature too (#40).
                                    r.clone().on_hover_ui(|ui| {
                                        ui.label(
                                            egui::RichText::new(crate::help::palette(it))
                                                .monospace(),
                                        );
                                    });
                                }
                                if sel && std::mem::take(&mut state.scroll) {
                                    r.scroll_to_me(None);
                                }
                            }
                            if let Some(row) = hovered_row {
                                let to = hover(state.selected, row, true, moved);
                                if to != state.selected {
                                    // Drawn with the new highlight next frame.
                                    state.selected = to;
                                    ui.ctx().request_repaint();
                                }
                            }
                        });
                    crate::theme::rule(ui);
                    if extra == 1 && state.selected == 0 {
                        // The statement it inserts, or why it can't.
                        let (line, color) = match state.quick.as_ref().map(|p| &p.result) {
                            Some(Ok((stmt, _))) => (stmt.as_str(), DIM),
                            Some(Err(e)) => (e.as_str(), ERROR),
                            None => ("checking…", DIM),
                        };
                        ui.add(
                            egui::Label::new(egui::RichText::new(line).color(color)).truncate(),
                        );
                    } else if let Some(it) = state
                        .selected
                        .checked_sub(extra)
                        .and_then(|s| matches.get(s))
                        .map(|&i| &items[i])
                    {
                        ui.add(
                            egui::Label::new(egui::RichText::new(it.doc.as_str()).color(DIM))
                                .truncate(),
                        );
                    }
                    ui.colored_label(
                        DIM,
                        if state.into.is_some() {
                            "type to filter · ↑↓ · Enter wires it in · Esc closes"
                        } else {
                            "type to filter, or an expression (_ is the source) · ↑↓ · Enter adds · Esc closes"
                        },
                    );
                });
        });
    let fresh = std::mem::take(&mut state.fresh);
    let drawn = area.response.rect.size();
    state.size = Some(state.size.map_or(drawn, |s| s.max(drawn)));
    if matches!(action, Action::Stay) && !fresh && area.response.clicked_elsewhere() {
        action = Action::Close;
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::Source;
    use isoline_lang::builtins::{self, Category};

    #[test]
    fn hover_and_keys_share_one_selection() {
        // The pointer moves onto row 3: it is selected.
        let s = hover(0, 3, true, true);
        assert_eq!(s, 3);
        // ↓ goes on from there, while the resting pointer stays on row 3.
        let s = step(s, 10, true, false);
        assert_eq!(s, 4);
        assert_eq!(hover(s, 3, true, false), 4);
        // ↑ at the top and ↓ at the bottom stay inside the list.
        assert_eq!(step(0, 10, false, true), 0);
        assert_eq!(step(9, 10, true, false), 9);
        assert_eq!(step(5, 0, true, false), 0);
        // A shorter list (the query changed) pulls it back in.
        assert_eq!(step(7, 3, false, false), 2);
        // Moving onto another row selects it again.
        assert_eq!(hover(4, 1, true, true), 1);
        assert_eq!(hover(4, 1, false, true), 4);
    }

    fn compiled(src: &str) -> isoline_lang::Compiled {
        // `image()` inserts a placeholder path, which no file backs here.
        isoline_lang::compile(
            src,
            &isoline_lang::Options {
                width: 16,
                height: 16,
                images: isoline_lang::Images::stub(),
                ..Default::default()
            },
        )
    }

    #[test]
    fn list_keys_wait_for_text_typed_before_them() {
        let text = |t: &str| Event::Text(t.into());
        let key = |k: Key| Event::Key {
            key: k,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let moved = Event::PointerMoved(egui::pos2(1.0, 2.0));
        // `fbm` then Enter in one frame: Enter waits for the query.
        let mut ev = vec![text("fbm"), key(Key::Enter), moved.clone(), text("x")];
        let held = hold_keys(&mut ev, false);
        assert_eq!(ev, vec![text("fbm"), moved.clone()]);
        assert_eq!(held, vec![key(Key::Enter), text("x")]);
        // Next frame the held keys come first; nothing more waits.
        let mut ev = held;
        assert!(hold_keys(&mut ev, false).is_empty());
        // Arrows before any text act at once.
        let mut ev = vec![key(Key::ArrowDown), text("a")];
        assert!(hold_keys(&mut ev, false).is_empty());
        // The frame the palette opens, all keyboard input waits.
        let mut ev = vec![text("f"), moved.clone(), key(Key::Enter)];
        let held = hold_keys(&mut ev, true);
        assert_eq!(ev, vec![moved]);
        assert_eq!(held, vec![text("f"), key(Key::Enter)]);
    }

    /// A quick-expression query (#87) puts its entry on row 0: Enter inserts
    /// it only once its live check passed for that very query; the other
    /// rows shift down by one. A plain name is still a fuzzy search.
    #[test]
    fn enter_on_a_quick_expression_needs_it_to_compile() {
        let items = items();
        let fbm = visible(&items, "fbm", None);
        assert!(!quick_row("fbm") && !quick_row("smooth_union"));
        // A lone operator symbol lists its operator first (#166), with no
        // quick-expression row; with an operand it is a quick expression.
        for sym in ["+", "-", "*", "/", "%", " - "] {
            assert!(!quick_row(sym), "{sym}");
            let m = visible(&items, sym, None);
            assert_eq!(items[m[0]].group, EXPR_GROUP, "{sym}");
            assert!(matches!(pick(sym, None, 0, &m), Action::Choose(i) if i == m[0]));
        }
        assert!(quick_row("*2") && quick_row("_ + 1"));
        assert!(matches!(pick("fbm", None, 0, &fbm), Action::Choose(i) if i == fbm[0]));
        let t = "let add = uv.x\n\nout o = add\n";
        let add = From {
            src: Source {
                name: "add".into(),
                output: None,
            },
            ty: Some(Type::Float),
        };
        let q = "(_ + 7) / 4";
        assert!(quick_row(q));
        let ok = crate::quick::preview(t, q, Some(&add));
        assert_eq!(
            ok.result,
            Ok(("let expr = (add + 7) / 4".into(), "float".into()))
        );
        assert!(matches!(pick(q, Some(&ok), 0, &[]), Action::Quick(s) if s == q));
        // Not checked yet, checked for another query, or broken: nothing.
        assert!(matches!(pick(q, None, 0, &[]), Action::Stay));
        assert!(matches!(pick("_ + 1", Some(&ok), 0, &[]), Action::Stay));
        let bad = crate::quick::preview(t, "(_ +", Some(&add));
        assert!(bad.result.is_err());
        assert!(matches!(pick("(_ +", Some(&bad), 0, &[]), Action::Stay));
        // Row 1 is the first match.
        assert!(matches!(pick(q, Some(&ok), 1, &[7]), Action::Choose(7)));
        assert!(matches!(pick(q, Some(&ok), 2, &[7]), Action::Close));
    }

    /// #97: `image` has its own category; "input" holds only the implicit
    /// values, `uv` then `texel`, and comes last but for "constant", `pi`
    /// then `tau` (#177).
    #[test]
    fn image_and_input_categories() {
        let names: Vec<&str> = Category::ALL.iter().map(|c| c.name()).collect();
        assert!(
            names.contains(&"image") && !names.contains(&"input"),
            "{names:?}"
        );
        assert_eq!(builtins::lookup("image")[0].category, Category::Image);
        let items = items();
        let group = |g: &str| -> Vec<&str> {
            items
                .iter()
                .filter(|it| it.group == g)
                .map(|it| it.name.as_str())
                .collect()
        };
        assert_eq!(group("image"), ["image"]);
        assert_eq!(group(INPUT_GROUP), ["uv", "texel"]);
        assert_eq!(group(CONSTANT_GROUP), ["pi", "tau"]);
        let groups: Vec<&str> = items.iter().rev().take(4).map(|it| it.group).collect();
        assert_eq!(
            groups,
            [CONSTANT_GROUP, CONSTANT_GROUP, INPUT_GROUP, INPUT_GROUP]
        );
        let uv = items.iter().position(|it| it.name == "uv").unwrap();
        assert!(matches!(items[uv].entry, Entry::Input("uv")));
        assert!(!items[uv].entry.takes_wire());
        // A palette from an output lists no implicit value: they take no
        // wire.
        for ty in [None, Some(Type::Vec2), Some(Type::Float)] {
            let shown = visible(&items, "", Some(ty));
            assert!(
                shown
                    .iter()
                    .all(|&i| !matches!(items[i].entry, Entry::Input(_)))
            );
        }
        // One opened on an input lists those of its type: `uv` first on a
        // vec2 input, `pi` first on a float one (#177); on any other, none.
        let into = |ty| -> Vec<&str> {
            visible_into(&items, "", Some(ty))
                .iter()
                .map(|&i| items[i].name.as_str())
                .collect()
        };
        assert_eq!(into(Type::Vec2), ["uv", "texel"]);
        assert_eq!(into(Type::Float), ["pi", "tau"]);
        assert_eq!(visible_into(&items, "tex", Some(Type::Vec2)).len(), 1);
        assert!(into(Type::Int).is_empty() && into(Type::Color).is_empty());
        assert!(visible_into(&items, "", None).is_empty());
        // No statement of their own: the canvas places them.
        let f = compiled("out o = 1").file;
        assert!(insert("out o = 1", &f, items[uv].entry, (0, 0), None).is_err());
        // The quick-expression row is off on an input.
        let mut st = State::new(Pos2::ZERO, Pos2::ZERO, None);
        st.query = "_ * 2".into();
        assert!(quick_row(st.pick_query()));
        st.into = Some(Target {
            node: 0,
            input: 0,
            corner: Pos2::ZERO,
        });
        assert!(!quick_row(st.pick_query()));
    }

    #[test]
    fn the_popup_opens_at_the_cursor_inside_the_window() {
        // #142: at the cursor when it fits, moved only as far as it must.
        let clip = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 800.0));
        let size = vec2(380.0, 360.0);
        assert_eq!(
            place(Pos2::new(100.0, 400.0), size, clip),
            Pos2::new(100.0, 400.0)
        );
        assert_eq!(
            place(Pos2::new(900.0, 700.0), size, clip),
            Pos2::new(620.0, 440.0)
        );
        assert_eq!(place(Pos2::new(-5.0, -5.0), size, clip), Pos2::ZERO);
        // Larger than the window: its top-left corner stays visible.
        assert_eq!(
            place(Pos2::new(50.0, 50.0), vec2(2000.0, 2000.0), clip),
            Pos2::ZERO
        );
    }
}
