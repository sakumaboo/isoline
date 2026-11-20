//! The add-node palette (#13, docs/DESIGN.md §14.3): a fuzzy-search popup
//! listing every builtin from the catalogue, grouped by its category, plus
//! "empty block".
//!
//! It opens from the `+` on an output port, or with a double-click or Tab on
//! empty canvas. Choosing an entry inserts a statement with default inputs at
//! the cursor's canvas position, as `#[pos(x, y)]` snapped to the grid
//! ([`insert`]):
//!
//! - a builtin becomes `let fbm2 = fbm(uv, freq=4, …)`: required inputs
//!   positionally, optional ones by name with their defaults;
//! - "empty block" becomes `block node(v: float = 0.0) -> o: float { v }`.
//!
//! Started from an output port, the new node's first input that takes the
//! port is wired from it: each input is tried in turn and the first one the
//! checker accepts wins, as for wiring (#11, [`crate::ports`]). The text goes
//! just after the source's statement (or at the end of the file), so
//! define-before-use holds, and the node gets a fresh name derived from the
//! builtin ([`unique_name`]).

use egui::{Event, Id, Key, Modifiers, Pos2, Rect, Sense, Stroke, Ui, vec2};
use isoline_core::Type;
use isoline_lang::ast::{File, StmtKind, is_swizzle};
use isoline_lang::builtins::{self, Builtin, CATALOGUE, Category, Dflt, Kind};

use crate::ports::{self, Source};
use crate::theme::{ACCENT, BORDER, DIM, PANEL, TEXT};

/// What an entry inserts.
#[derive(Clone, Copy, Debug)]
pub enum Entry {
    Builtin(&'static Builtin),
    EmptyBlock,
}

/// One line of the palette.
#[derive(Clone, Debug)]
pub struct Item {
    pub name: &'static str,
    /// The category heading it is listed under.
    pub group: &'static str,
    pub doc: &'static str,
    pub entry: Entry,
}

/// The heading of "empty block".
pub const BLOCK_GROUP: &str = "block";
/// The name "empty block" derives node names from.
const BLOCK_BASE: &str = "node";

/// Every entry, in palette order: "empty block", then the builtins by
/// category (in the catalogue's category order), one per name.
pub fn items() -> Vec<Item> {
    let mut v = vec![Item {
        name: "empty block",
        group: BLOCK_GROUP,
        doc: "A new block with one input and one output, to fill in.",
        entry: Entry::EmptyBlock,
    }];
    // Overloads may sit in different categories: list each name once, under
    // its first.
    let mut seen: Vec<&str> = Vec::new();
    for cat in Category::ALL {
        for b in CATALOGUE.iter().filter(|b| b.category == cat) {
            if seen.contains(&b.name) {
                continue;
            }
            seen.push(b.name);
            v.push(Item {
                name: b.name,
                group: cat.name(),
                doc: b.doc,
                entry: Entry::Builtin(b),
            });
        }
    }
    v
}

/// How well `query` fuzzily matches `name` (higher is better), or `None` if
/// its characters do not all appear in order. Matches at the start, after
/// `_` or a space, and runs of consecutive characters score higher; exact
/// and prefix matches beat everything; shorter names win ties.
pub fn score(query: &str, name: &str) -> Option<i32> {
    let q: Vec<char> = query
        .to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let s: Vec<char> = name.to_lowercase().chars().collect();
    if q.is_empty() {
        return Some(0);
    }
    let mut score = 0;
    let mut at = 0;
    let mut prev: Option<usize> = None;
    for &c in &q {
        let i = at + s[at..].iter().position(|&x| x == c)?;
        score += 1;
        if i == 0 {
            score += 15;
        } else if matches!(s[i - 1], '_' | ' ') {
            score += 10;
        }
        match prev {
            Some(p) if p + 1 == i => score += 8,
            Some(p) => score -= ((i - p - 1) as i32).min(5),
            None => score -= (i as i32).min(5),
        }
        prev = Some(i);
        at = i + 1;
    }
    let q: String = q.into_iter().collect();
    let s: String = s.into_iter().collect();
    if s == q {
        score += 100;
    } else if s.starts_with(&q) {
        score += 30;
    }
    Some(score * 4 - s.len() as i32)
}

/// The items matching `query`, best first (indices into `items`). An empty
/// query lists everything in palette order. A query that matches no name
/// may still match a category heading (`noise`), ranked below name matches.
pub fn search(items: &[Item], query: &str) -> Vec<usize> {
    if query.trim().is_empty() {
        return (0..items.len()).collect();
    }
    let mut hits: Vec<(i32, usize)> = items
        .iter()
        .enumerate()
        .filter_map(|(i, it)| {
            score(query, it.name)
                .or_else(|| score(query, it.group).map(|s| s - 1000))
                .map(|s| (s, i))
        })
        .collect();
    hits.sort_by_key(|&(s, i)| (std::cmp::Reverse(s), i));
    hits.into_iter().map(|(_, i)| i).collect()
}

pub(crate) const KEYWORDS: [&str; 6] = ["param", "let", "out", "set", "block", "in"];
/// Implicit values and constants, which the checker will not let a
/// statement redefine.
pub(crate) const RESERVED: [&str; 6] = ["uv", "texel", "pi", "tau", "true", "false"];

/// Whether `name` may name a new node: not a keyword, implicit value,
/// builtin, swizzle (`xy`, `rgb`) or name already defined in `file`.
pub(crate) fn free(file: &File, name: &str) -> bool {
    !KEYWORDS.contains(&name)
        && !RESERVED.contains(&name)
        && !is_swizzle(name)
        && builtins::lookup(name).is_empty()
        && !file.stmts.iter().any(|s| s.name.name == name)
}

/// A fresh name derived from `base`: `base` itself when it is free,
/// otherwise `base2`, `base3`, … (so `fbm`, a builtin, gives `fbm2`).
pub fn unique_name(file: &File, base: &str) -> String {
    if free(file, base) {
        return base.to_string();
    }
    (2..)
        .map(|n| format!("{base}{n}"))
        .find(|n| free(file, n))
        .unwrap_or_default()
}

/// A literal standing in for a required input of kind `k`.
fn placeholder(k: Kind) -> String {
    match k {
        Kind::Float | Kind::Generic | Kind::FloatField | Kind::ConstFloat => "0.5".into(),
        Kind::ConstInt => "1".into(),
        Kind::Freq => "8".into(),
        Kind::Vec2 | Kind::Field => "uv".into(),
        Kind::Vec3 => "vec3(0.5, 0.5, 0.5)".into(),
        Kind::Vec4 => "vec4(0.5, 0.5, 0.5, 1.0)".into(),
        Kind::Color => "#808080".into(),
        Kind::Sdf | Kind::SdfField => "as_sdf(length(uv - 0.5) - 0.25)".into(),
        Kind::Stops => "[0.0: #000000, 1.0: #ffffff]".into(),
        Kind::Enum(opts) => opts.first().copied().unwrap_or("0").into(),
    }
}

/// A default number as source: an integer for integer kinds, else a float
/// literal (`4` for a frequency, `0.5` for a gain).
fn number(v: f64, k: Kind) -> String {
    let int = matches!(k, Kind::ConstInt | Kind::Freq) && v.fract() == 0.0;
    if int {
        format!("{}", v as i64)
    } else {
        let mut s = format!("{v}");
        if !s.contains('.') {
            s.push_str(".0");
        }
        s
    }
}

/// The call `b(…)` with every input at its default, except input `wire`,
/// which takes `src`. Required inputs (and leading `uv` inputs) are
/// positional; the rest are named.
pub fn call(b: &Builtin, wire: Option<(usize, &str)>) -> String {
    let mut args = Vec::new();
    let mut named = false;
    for (j, p) in b.params.iter().enumerate() {
        let wired = wire.filter(|&(w, _)| w == j).map(|(_, s)| s.to_string());
        let value = match p.default {
            Dflt::Required => wired.unwrap_or_else(|| placeholder(p.kind)),
            Dflt::Uv => wired.unwrap_or_else(|| "uv".into()),
            Dflt::Num(v) => wired.unwrap_or_else(|| number(v, p.kind)),
            Dflt::Enum(s) => wired.unwrap_or_else(|| s.into()),
        };
        named |= !matches!(p.default, Dflt::Required | Dflt::Uv);
        args.push(if named {
            format!("{}={value}", p.name)
        } else {
            value
        });
    }
    format!("{}({})", b.name, args.join(", "))
}

/// Where the inserted node takes its wire from: an output port.
#[derive(Clone, Debug)]
pub struct From {
    pub src: Source,
    /// The port's type, used to type an empty block's input.
    pub ty: Option<Type>,
}

/// The result of an insertion.
#[derive(Clone, Debug, PartialEq)]
pub struct Inserted {
    pub text: String,
    /// The new node's name.
    pub name: String,
}

/// The statement index defining top-level `name` (a param, `let` or block).
fn defining(file: &File, name: &str) -> Option<usize> {
    file.stmts
        .iter()
        .position(|s| s.name.name == name && !matches!(s.kind, StmtKind::Out | StmtKind::Set))
}

/// `text` with statement `body` (one or more lines, no attribute) inserted
/// with a `#[pos(x, y)]` line above it: after statement `after` or at the
/// end, separated by a blank line.
fn place(text: &str, file: &File, body: &str, at: (i64, i64), after: Option<usize>) -> String {
    let nl = ports::newline(text);
    let body = body.replace('\n', nl);
    let stmt = format!("#[pos({}, {})]{nl}{body}{nl}", at.0, at.1);
    let mut out = text.to_string();
    match after {
        Some(i) => {
            let end = ports::line_end(text, file.stmts[i].span.end as usize);
            let lead = if text[..end].ends_with('\n') { "" } else { nl };
            out.insert_str(end, &format!("{lead}{nl}{stmt}"));
        }
        None => {
            let lead = if text.is_empty() {
                ""
            } else if text.ends_with('\n') {
                nl
            } else {
                "\n\n"
            };
            out.push_str(&format!("{}{stmt}", lead.replace('\n', nl)));
        }
    }
    let was_clean = isoline_lang::fmt::format(text).is_ok_and(|f| f == text);
    match isoline_lang::fmt::format(&out) {
        Ok(f) if was_clean => f,
        _ => out,
    }
}

/// The error messages inside the statement named `name` in `text`.
fn errors_of(text: &str, name: &str) -> Vec<String> {
    let parsed = isoline_lang::parser::parse(text);
    if let Some(d) = parsed.diagnostics.iter().find(|d| d.is_error()) {
        return vec![d.message.clone()];
    }
    let (_, diags) = isoline_lang::check::check(&parsed.file, &[]);
    let Some(s) = parsed
        .file
        .stmts
        .iter()
        .find(|s| s.name.name == name && matches!(s.kind, StmtKind::Let | StmtKind::Block))
    else {
        return vec![format!("`{name}` was not inserted")];
    };
    ports::errors_in(&diags, s.span)
        .into_iter()
        .map(|d| d.message.clone())
        .collect()
}

/// Insert `entry` into `text` (whose parse is `file`) at canvas position `at`
/// (already snapped), wired from `from` if given. The new statement goes
/// after the source's statement, or at the end of the file.
pub fn insert(
    text: &str,
    file: &File,
    entry: Entry,
    at: (i64, i64),
    from: Option<&From>,
) -> Result<Inserted, String> {
    let base = match entry {
        Entry::Builtin(b) => b.name,
        Entry::EmptyBlock => BLOCK_BASE,
    };
    let name = unique_name(file, base);
    let after = from.and_then(|f| defining(file, &f.src.name));
    let src = from.map(|f| f.src.text());
    // The candidate statements, in order of preference.
    let bodies: Vec<String> = match entry {
        Entry::Builtin(b) => match &src {
            None => vec![format!("let {name} = {}", call(b, None))],
            Some(s) => (0..b.params.len())
                .map(|j| format!("let {name} = {}", call(b, Some((j, s)))))
                .collect(),
        },
        Entry::EmptyBlock => {
            let ty = from.map_or(Some(Type::Float), |f| f.ty);
            let value = src.clone().unwrap_or_else(|| "0.0".into());
            let body = match ty {
                Some(t) => format!("block {name}(v: {t} = {value}) -> o: {t} {{\n    v\n}}"),
                None => format!("block {name}(v = {value}) -> o {{\n    v\n}}"),
            };
            vec![body]
        }
    };
    let mut first_error = None;
    for body in &bodies {
        let new = place(text, file, body, at, after);
        match errors_of(&new, &name).into_iter().next() {
            None => return Ok(Inserted { text: new, name }),
            Some(e) => {
                first_error.get_or_insert(e);
            }
        }
    }
    let what = match entry {
        Entry::Builtin(b) => b.name,
        Entry::EmptyBlock => "an empty block",
    };
    Err(match src {
        Some(s) => format!("can't connect {s} to {what}: no input takes it"),
        None => format!(
            "can't add {what}: {}",
            first_error.unwrap_or_else(|| "it does not compile".into())
        ),
    })
}

// ---- the popup --------------------------------------------------------------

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
    /// Opened this frame.
    pub fresh: bool,
    /// The selection moved by key: scroll it into view.
    scroll: bool,
    /// Keyboard input held back from an earlier frame ([`hold_keys`]).
    held: Vec<Event>,
}

impl State {
    pub fn new(anchor: Pos2, at: Pos2, from: Option<(usize, usize)>) -> State {
        State {
            query: String::new(),
            selected: 0,
            anchor,
            at,
            from,
            fresh: true,
            scroll: false,
            held: Vec::new(),
        }
    }
}

/// What the popup asks for.
pub enum Action {
    Stay,
    Close,
    /// Insert this item (an index into `items`).
    Choose(usize),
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
    let matches = search(items, &state.query);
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
    if down {
        state.selected = (state.selected + 1).min(matches.len().saturating_sub(1));
        state.scroll = true;
    }
    if up {
        state.selected = state.selected.saturating_sub(1);
        state.scroll = true;
    }
    state.selected = state.selected.min(matches.len().saturating_sub(1));
    if enter {
        return matches
            .get(state.selected)
            .map_or(Action::Close, |&i| Action::Choose(i));
    }
    // The whole popup: text field, list, doc line and key hint, with margins.
    let size = vec2(WIDTH + 18.0, LIST_H + 140.0);
    let max = (clip.max - size).max(clip.min);
    let pos = state.anchor.clamp(clip.min, max);
    let mut action = Action::Stay;
    let area = egui::Area::new(Id::unique("isoline-add-node"))
        .order(egui::Order::Foreground)
        .fixed_pos(pos)
        .show(ui.ctx(), |ui| {
            egui::Frame::NONE
                .fill(PANEL)
                .stroke(Stroke::new(1.0, ACCENT))
                .inner_margin(8.0)
                .show(ui, |ui| {
                    ui.set_width(WIDTH);
                    ui.horizontal(|ui| {
                        ui.colored_label(ACCENT, "+");
                        let before = state.query.clone();
                        let r = ui.add(
                            egui::TextEdit::singleline(&mut state.query)
                                .frame(egui::Frame::NONE)
                                .hint_text(if state.from.is_some() {
                                    "add a node wired from this port"
                                } else {
                                    "add a node"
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
                    ui.colored_label(BORDER, "─".repeat(46));
                    let matches = search(items, &state.query);
                    if matches.is_empty() {
                        ui.colored_label(DIM, "no match");
                    }
                    let grouped = state.query.trim().is_empty();
                    egui::ScrollArea::vertical()
                        .max_height(LIST_H)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            let mut group = "";
                            for (row, &i) in matches.iter().enumerate() {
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
                                let r = ui.add(
                                    egui::Label::new(egui::RichText::new(text).color(if sel {
                                        ACCENT
                                    } else {
                                        TEXT
                                    }))
                                    .sense(Sense::click()),
                                );
                                if r.clicked() {
                                    action = Action::Choose(i);
                                }
                                if r.hovered() {
                                    r.clone().on_hover_text(it.doc);
                                }
                                if sel && std::mem::take(&mut state.scroll) {
                                    r.scroll_to_me(None);
                                }
                            }
                        });
                    ui.colored_label(BORDER, "─".repeat(46));
                    if let Some(it) = matches.get(state.selected).map(|&i| &items[i]) {
                        ui.add(egui::Label::new(egui::RichText::new(it.doc).color(DIM)).truncate());
                    }
                    ui.colored_label(DIM, "type to filter · ↑↓ · Enter adds · Esc closes");
                });
        });
    let fresh = std::mem::take(&mut state.fresh);
    if matches!(action, Action::Stay) && !fresh && area.response.clicked_elsewhere() {
        action = Action::Close;
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compiled(src: &str) -> isoline_lang::Compiled {
        crate::doc::compile_at(src, 16)
    }

    fn example() -> String {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples");
        std::fs::read_to_string(format!("{dir}/bricks_blocks.isoline")).unwrap()
    }

    fn builtin(name: &str) -> Entry {
        Entry::Builtin(builtins::lookup(name)[0])
    }

    /// Compiles without errors and `fmt` leaves it unchanged.
    fn clean(text: &str) {
        let c = compiled(text);
        assert!(!c.has_errors(), "{text}\n{:?}", c.diagnostics);
        assert_eq!(isoline_lang::fmt::format(text).unwrap(), text);
    }

    fn uv() -> From {
        From {
            src: Source {
                name: "uv".into(),
                output: None,
            },
            ty: Some(Type::Vec2),
        }
    }

    fn stmt(text: &str, name: &str) -> usize {
        compiled(text)
            .file
            .stmts
            .iter()
            .position(|s| s.name.name == name && s.kind != StmtKind::Out)
            .unwrap_or_else(|| panic!("no {name}"))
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

    #[test]
    fn items_are_grouped_by_category() {
        let items = items();
        assert_eq!(items[0].name, "empty block");
        let groups: Vec<&str> = items.iter().map(|i| i.group).fold(Vec::new(), |mut v, g| {
            if v.last() != Some(&g) {
                v.push(g);
            }
            v
        });
        // Each group appears once, in category order.
        let mut distinct = groups.clone();
        distinct.sort_unstable();
        distinct.dedup();
        assert_eq!(groups.len(), distinct.len(), "{groups:?}");
        assert_eq!(groups[0], BLOCK_GROUP);
        assert!(groups.contains(&"noise") && groups.contains(&"math"));
        assert!(groups.len() > 5, "{groups:?}");
        // One entry per builtin name.
        let fbm = items.iter().filter(|i| i.name == "fbm").count();
        assert_eq!(fbm, 1);
        let names = builtins::names();
        let mut distinct = names.clone();
        distinct.sort_unstable();
        distinct.dedup();
        assert_eq!(items.len(), distinct.len() + 1);
    }

    #[test]
    fn fuzzy_ranking() {
        let items = items();
        let top = |q: &str| items[search(&items, q)[0]].name;
        assert_eq!(top("fbm"), "fbm");
        assert_eq!(top("worl"), "worley", "shorter wins among prefixes");
        assert_eq!(top("un"), "union", "a prefix beats a later word");
        assert_eq!(top("nfh"), "normal_from_height", "word starts");
        assert_eq!(top("smun"), "smooth_union");
        assert_eq!(top("empty"), "empty block");
        assert_eq!(top("grad map"), "gradient_map");
        // Exact beats prefix: `mix` before anything starting with `mix`.
        assert!(score("mix", "mix") > score("mix", "mixer"));
        assert!(score("sm", "smoothstep") > score("sm", "posterize_smooth"));
        assert_eq!(score("zz", "fbm"), None);
        assert_eq!(score("bf", "fbm"), None, "order matters");
        // A category name finds its members, after any name match.
        let noise = search(&items, "noise");
        assert!(!noise.is_empty());
        assert!(noise.iter().all(|&i| items[i].group == "noise"));
        // An empty query lists everything in palette order.
        assert_eq!(search(&items, " "), (0..items.len()).collect::<Vec<_>>());
    }

    #[test]
    fn names_are_fresh() {
        let t = "let fbm2 = fbm(uv)\nlet node = 1.0\nlet circle3 = 0.0\nout o = fbm2\n";
        let file = compiled(t).file;
        // Builtin names are avoided.
        assert_eq!(unique_name(&file, "fbm"), "fbm3");
        assert_eq!(unique_name(&file, "circle"), "circle2");
        assert_eq!(unique_name(&file, "node"), "node2");
        assert_eq!(unique_name(&file, "grain"), "grain");
        // Swizzles, keywords and implicit values too.
        assert_eq!(unique_name(&file, "xy"), "xy2");
        assert_eq!(unique_name(&file, "rgb"), "rgb2");
        assert_eq!(unique_name(&file, "uv"), "uv2");
        assert_eq!(unique_name(&file, "block"), "block2");
        // `out` names count as taken, too.
        assert_eq!(unique_name(&file, "o"), "o2");
    }

    #[test]
    fn every_builtin_inserts_compiling_fmt_clean_text() {
        let t = example();
        let file = compiled(&t).file;
        for it in items() {
            let r = insert(&t, &file, it.entry, (40, 600), None)
                .unwrap_or_else(|e| panic!("{}: {e}", it.name));
            clean(&r.text);
            assert!(r.text.contains("#[pos(40, 600)]\n"), "{}", it.name);
            // Idempotent: formatting again changes nothing.
            let f = isoline_lang::fmt::format(&r.text).unwrap();
            assert_eq!(isoline_lang::fmt::format(&f).unwrap(), f);
        }
        let r = insert(&t, &file, builtin("fbm"), (40, 600), None).unwrap();
        assert_eq!(r.name, "fbm2");
        assert!(
            r.text.contains("\n\n#[pos(40, 600)]\nlet fbm2 = fbm(uv, "),
            "{}",
            r.text
        );
    }

    #[test]
    fn empty_block_inserts_a_minimal_block() {
        let t = example();
        let file = compiled(&t).file;
        let r = insert(&t, &file, Entry::EmptyBlock, (0, 480), None).unwrap();
        assert_eq!(r.name, "node");
        assert!(
            r.text
                .ends_with("#[pos(0, 480)]\nblock node(v: float = 0.0) -> o: float {\n    v\n}\n"),
            "{}",
            r.text
        );
        clean(&r.text);
        // A second one gets a fresh name.
        let file = compiled(&r.text).file;
        let r2 = insert(&r.text, &file, Entry::EmptyBlock, (0, 600), None).unwrap();
        assert_eq!(r2.name, "node2");
        clean(&r2.text);
    }

    #[test]
    fn insertion_goes_after_dependencies() {
        let t = example();
        let file = compiled(&t).file;
        // Unwired: at the end of the file.
        let r = insert(&t, &file, builtin("perlin"), (0, 0), None).unwrap();
        assert!(r.text.starts_with(&t), "appended");
        // Wired from `gap`: just after its statement, before its first use.
        let gap = From {
            src: Source {
                name: "gap".into(),
                output: None,
            },
            ty: Some(Type::Float),
        };
        let r = insert(&t, &file, builtin("smoothstep"), (100, 240), Some(&gap)).unwrap();
        clean(&r.text);
        let new = stmt(&r.text, &r.name);
        assert_eq!(new, stmt(&r.text, "gap") + 1, "{}", r.text);
        assert!(new < stmt(&r.text, "shape"));
        // Wired from a block: after the block.
        let mask = From {
            src: Source {
                name: "mask".into(),
                output: None,
            },
            ty: Some(Type::Float),
        };
        let r = insert(&t, &file, builtin("invert"), (880, 300), Some(&mask)).unwrap();
        clean(&r.text);
        assert_eq!(stmt(&r.text, &r.name), stmt(&r.text, "mask") + 1);
        assert!(r.text.contains(&format!("let {} = invert(mask", r.name)));
    }

    #[test]
    fn wired_from_a_port_takes_the_first_compatible_input() {
        let t = example();
        let file = compiled(&t).file;
        // fbm from uv: `p` (a vec2) takes it.
        let r = insert(&t, &file, builtin("fbm"), (600, 400), Some(&uv())).unwrap();
        clean(&r.text);
        assert!(r.text.contains("let fbm2 = fbm(uv, freq="), "{}", r.text);
        // The graph has the edge uv → fbm2.
        let c = compiled(&r.text);
        let g = crate::graph::build(&r.text, &c);
        let f = g.nodes.iter().position(|n| n.name == "fbm2").unwrap();
        let u = g.nodes.iter().position(|n| n.name == "uv").unwrap();
        assert!(g.edges.iter().any(|e| e.from == u && e.to == f));
        // mix from `height` (a float): its first input `a`.
        let h = From {
            src: Source {
                name: "height".into(),
                output: None,
            },
            ty: Some(Type::Float),
        };
        let r = insert(&t, &file, builtin("mix"), (1000, 400), Some(&h)).unwrap();
        clean(&r.text);
        assert!(
            r.text.contains(&format!("let {} = mix(height, ", r.name)),
            "{}",
            r.text
        );
        // An empty block from a port: typed like the port.
        let r = insert(&t, &file, Entry::EmptyBlock, (0, 0), Some(&uv())).unwrap();
        assert!(
            r.text.contains("block node(v: vec2 = uv) -> o: vec2 {"),
            "{}",
            r.text
        );
        clean(&r.text);
        // A source no input takes is refused.
        let c = From {
            src: Source {
                name: "nope".into(),
                output: None,
            },
            ty: None,
        };
        let e = insert(&t, &file, builtin("fbm"), (0, 0), Some(&c)).unwrap_err();
        assert!(e.contains("can't connect nope to fbm"), "{e}");
    }
}
