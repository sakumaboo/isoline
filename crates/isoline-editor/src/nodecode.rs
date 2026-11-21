//! Editing a node's code on the canvas (#15).
//!
//! Expanding a block node opens an editor holding only the block's body: the
//! lets and the tail between `{` and `}`. A plain `let`, `param` or `out`
//! node opens a one-line editor on its whole statement (#47); "edit" in the
//! node's menu opens the whole item, a block's header and body included.
//! Every keystroke rewrites only that region of the file, through the shared
//! history, so the full-file code pane, the canvas and the preview follow as
//! they do for typing in the code pane.
//!
//! The pure parts live here. A [`Region`] is the part of the file an editor
//! shows: a byte range plus the indentation the editor hides. A body is
//! shown de-indented ([`display`]) and written back re-indented
//! ([`write`]); [`to_file`] and [`to_display`] map cursors between the two,
//! so the code pane's cursor can mirror the node editor's. [`shift`] follows
//! a region through an edit made elsewhere (an undo, a canvas edit), which
//! matters while a parse error leaves no fresh spans to read it from.

use std::ops::Range;

use isoline_lang::{Severity, Span};

/// The egui id of the node editor's text field.
pub const NODE_CODE_ID: &str = "isoline-node-code";

/// What a node editor edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A block's body, between `{` and `}`.
    Body,
    /// A whole plain `let`, `param` or `out` statement, from its keyword
    /// (attributes are not shown).
    Statement,
    /// A whole block item, from `block` to `}`.
    Item,
    /// A statement that failed to parse (#49): its text after any
    /// attributes that parsed. When it parses again the editor follows it
    /// as the statement or block it became.
    Broken,
}

impl Kind {
    /// One-line editors close on Enter; the others type a newline.
    pub fn one_line(self) -> bool {
        self == Kind::Statement
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Body => "body",
            Kind::Statement => "statement",
            Kind::Item => "block",
            Kind::Broken => "broken statement",
        }
    }
}

/// The file bytes `start..end` an editor shows, with `indent` taken off the
/// front of every line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Region {
    pub start: usize,
    pub end: usize,
    pub indent: String,
}

impl Region {
    /// A region shown as it is (a let's value, a block header).
    pub fn plain(start: usize, end: usize) -> Region {
        Region {
            start,
            end,
            indent: String::new(),
        }
    }
}

fn is_blank(c: char) -> bool {
    c == ' ' || c == '\t'
}

/// What the node editor shows of an error item (#49): its text after any
/// attributes that parsed, as it is.
pub fn broken_region(text: &str, e: &isoline_lang::ast::ErrorItem) -> Region {
    let end = e.span.end as usize;
    let start = e.attr_groups.last().map_or(e.span.start as usize, |g| {
        let after = g.end as usize;
        end - text[after..end].trim_start().len()
    });
    Region::plain(start, end)
}

/// The region of a block body whose braces span `body` (`{` to `}`). In the
/// usual formatted layout it is the lines between the brace lines, without
/// the newline before `}`: the editor shows `let …` to the tail, nothing
/// else. A body written on the brace lines (`{ a }`) is shown from its first
/// to its last non-blank character.
pub fn body_region(text: &str, body: Span) -> Region {
    let open = body.start as usize;
    let close = (body.end as usize).saturating_sub(1).max(open);
    let inner = open + 1;
    let mut start = inner;
    let after = &text[inner..close];
    let lead = after.len() - after.trim_start_matches(is_blank).len();
    start += lead;
    if text[start..].starts_with("\r\n") {
        start += 2;
    } else if text[start..].starts_with('\n') {
        start += 1;
    }
    let before = &text[start.min(close)..close];
    let mut end = start.min(close) + before.trim_end_matches(is_blank).len();
    if text[..end].ends_with('\n') && end > start {
        end -= 1;
        if text[..end].ends_with('\r') && end > start {
            end -= 1;
        }
    }
    let end = end.max(start);
    let start = start.min(end);
    Region {
        start,
        end,
        indent: common_indent(&text[start..end]),
    }
}

/// The longest run of spaces and tabs that starts every non-blank line.
fn common_indent(s: &str) -> String {
    let mut common: Option<&str> = None;
    for line in s.split('\n') {
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        let ws = &line[..line.len() - line.trim_start_matches(is_blank).len()];
        common = Some(match common {
            None => ws,
            Some(c) => {
                let n = c
                    .bytes()
                    .zip(ws.bytes())
                    .take_while(|(a, b)| a == b)
                    .count();
                &c[..n]
            }
        });
    }
    common.unwrap_or("").to_owned()
}

/// How many bytes of `line` the editor hides: the indent, or the line's
/// leading blanks when it has fewer (a blank line).
fn cut(line: &str, indent: &str) -> usize {
    if line.starts_with(indent) {
        indent.len()
    } else {
        let lead = line.len() - line.trim_start_matches(is_blank).len();
        lead.min(indent.len())
    }
}

/// Each line of the region's file text: its byte range relative to
/// `r.start` (without the `\n`) and the bytes [`cut`] off its front.
fn lines(text: &str, r: &Region) -> Vec<(Range<usize>, usize)> {
    let s = &text[r.start..r.end];
    let mut out = Vec::new();
    let mut at = 0;
    for line in s.split('\n') {
        out.push((at..at + line.len(), cut(line, &r.indent)));
        at += line.len() + 1;
    }
    out
}

/// The region's text as the editor shows it: de-indented.
pub fn display(text: &str, r: &Region) -> String {
    let s = &text[r.start..r.end];
    lines(text, r)
        .into_iter()
        .map(|(l, c)| &s[l.start + c..l.end])
        .collect::<Vec<_>>()
        .join("\n")
}

/// The editor's text as file text: `indent` put back on every non-empty line.
pub fn reindent(shown: &str, indent: &str) -> String {
    shown
        .split('\n')
        .map(|l| {
            if l.is_empty() {
                String::new()
            } else {
                format!("{indent}{l}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Replace the region with the editor's text `shown`: the new file text and
/// the region it now covers. Bytes outside the region never change.
pub fn write(text: &str, r: &Region, shown: &str) -> (String, Region) {
    let body = reindent(shown, &r.indent);
    // Text typed into an empty `{\n}` body gets its own line.
    let own_line = r.start == r.end
        && !body.is_empty()
        && text[..r.start].ends_with('\n')
        && text[r.end..].trim_start_matches(is_blank).starts_with('}');
    let mut out = String::with_capacity(text.len() + body.len() + 1);
    out.push_str(&text[..r.start]);
    out.push_str(&body);
    if own_line {
        out.push('\n');
    }
    out.push_str(&text[r.end..]);
    let region = Region {
        start: r.start,
        end: r.start + body.len(),
        indent: r.indent.clone(),
    };
    (out, region)
}

/// A byte offset in the editor's text → the file offset it shows.
pub fn to_file(text: &str, r: &Region, shown: usize) -> usize {
    let mut d = 0;
    for (l, c) in lines(text, r) {
        let len = l.len() - c;
        if shown <= d + len {
            return r.start + l.start + c + (shown - d);
        }
        d += len + 1;
    }
    r.end
}

/// A file offset → the byte offset in the editor's text that shows it.
/// Offsets before or after the region clamp to its ends; one inside a
/// line's hidden indent goes to the start of the line.
pub fn to_display(text: &str, r: &Region, file: usize) -> usize {
    let f = file.clamp(r.start, r.end) - r.start;
    let mut d = 0;
    for (l, c) in lines(text, r) {
        if f <= l.end {
            return d + f.saturating_sub(l.start + c).min(l.len() - c);
        }
        d += l.len() - c + 1;
    }
    d.saturating_sub(1)
}

/// Where the editor panel of size `size` goes for a node whose box on
/// screen is `node`, inside `clip` (#43). It never covers the node, so its
/// ports stay reachable: below it when there is room, else above, else to
/// its right (clear of the output ports' `+`), else to its left. When
/// nothing fits, it goes on the side with the most room, clamped inside
/// `clip`.
pub fn panel_pos(node: egui::Rect, size: egui::Vec2, clip: egui::Rect) -> egui::Pos2 {
    use egui::pos2;
    const GAP: f32 = 6.0;
    /// Room for the output ports and the `+` beside them.
    const SIDE_GAP: f32 = 34.0;
    const MARGIN: f32 = 4.0;
    let inner = clip.shrink(MARGIN);
    let fits = |p: egui::Pos2| inner.contains_rect(egui::Rect::from_min_size(p, size));
    // Slide along the node's edge to stay inside the clip.
    let along_x = |x: f32| x.min(inner.right() - size.x).max(inner.left());
    let along_y = |y: f32| y.min(inner.bottom() - size.y).max(inner.top());
    let below = pos2(along_x(node.left()), node.bottom() + GAP);
    let above = pos2(along_x(node.left()), node.top() - GAP - size.y);
    let right = pos2(node.right() + SIDE_GAP, along_y(node.top()));
    let left = pos2(node.left() - SIDE_GAP - size.x, along_y(node.top()));
    if let Some(p) = [below, above, right, left].into_iter().find(|&p| fits(p)) {
        return p;
    }
    // Nothing fits: the side with the most room, clamped.
    let room = [
        (inner.bottom() - node.bottom(), below),
        (node.top() - inner.top(), above),
        (inner.right() - node.right(), right),
        (node.left() - inner.left(), left),
    ];
    let best = room
        .iter()
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map_or(below, |r| r.1);
    let max = (inner.max - size).max(inner.min);
    best.clamp(inner.min, max)
}

/// What closes an open node editor this frame (#43). Losing keyboard focus
/// alone does not: the OS window losing focus (alt-tab) drops egui's focus,
/// and the editor must survive that.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Frame {
    /// Esc was pressed while the editor had the keyboard.
    pub esc: bool,
    /// Enter was pressed in a one-line editor.
    pub enter: bool,
    /// A pointer button went down outside the panel.
    pub pressed_outside: bool,
    /// Another text field took the keyboard (the code pane, a palette).
    pub other_focused: bool,
    /// The editor is still settling after the click that opened it.
    pub settling: bool,
}

/// What the editor does after this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum After {
    Stay,
    Close,
}

impl Frame {
    pub fn after(self) -> After {
        if self.esc || self.enter {
            return After::Close;
        }
        if self.settling {
            return After::Stay;
        }
        if self.pressed_outside || self.other_focused {
            After::Close
        } else {
            After::Stay
        }
    }
}

/// A diagnostic as the code pane draws it: byte range, severity, message.
pub type Diag = (Range<usize>, Severity, String);

/// The diagnostics whose span lies inside the region, with their ranges
/// moved into the editor's text.
pub fn diags_in(text: &str, r: &Region, diags: &[Diag]) -> Vec<Diag> {
    diags
        .iter()
        .filter(|(s, _, _)| s.start >= r.start && s.end <= r.end && s.end <= text.len())
        .map(|(s, sev, m)| {
            let a = to_display(text, r, s.start);
            let b = to_display(text, r, s.end).max(a);
            (a..b, *sev, m.clone())
        })
        .collect()
}

/// Follow a region through an edit made elsewhere: `old` became `new`. The
/// edit is found as the bytes between the common prefix and suffix. An edit
/// before the region moves it, one inside it grows or shrinks it, one after
/// it leaves it alone; `None` when the edit straddles a boundary.
pub fn shift(r: &Region, old: &str, new: &str) -> Option<Region> {
    if old == new {
        return Some(r.clone());
    }
    let (o, n) = (old.as_bytes(), new.as_bytes());
    let p = o.iter().zip(n).take_while(|(a, b)| a == b).count();
    let max_q = o.len().min(n.len()) - p;
    let q = o
        .iter()
        .rev()
        .zip(n.iter().rev())
        .take(max_q)
        .take_while(|(a, b)| a == b)
        .count();
    let old_end = o.len() - q;
    let new_end = n.len() - q;
    let delta = new_end as isize - old_end as isize;
    let moved = |x: usize| x.saturating_add_signed(delta);
    if old_end <= r.start {
        Some(Region {
            start: moved(r.start),
            end: moved(r.end),
            indent: r.indent.clone(),
        })
    } else if p >= r.end {
        Some(r.clone())
    } else if p >= r.start && old_end <= r.end {
        Some(Region {
            start: r.start,
            end: moved(r.end),
            indent: r.indent.clone(),
        })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &str = "param rows: int = 8\n\
        \n\
        block shape(rows: int = rows) -> s: sdf {\n    \
        let b = bricks(uv, rows=rows)\n\
        \n    \
        let chip = fbm(uv) * 0.04\n    \
        (b + chip) |> round(0.01)\n\
        }\n\
        \n\
        out o = shape\n";

    fn body_span(text: &str) -> Span {
        let open = text.find('{').unwrap();
        let close = text.rfind('}').unwrap();
        Span::new(open, close + 1)
    }

    fn body(text: &str) -> Region {
        body_region(text, body_span(text))
    }

    #[test]
    fn body_shows_only_the_lines_between_the_braces_de_indented() {
        let r = body(SRC);
        assert_eq!(r.indent, "    ");
        assert!(SRC[r.start..r.end].starts_with("    let b"));
        assert!(SRC[r.start..r.end].ends_with("round(0.01)"));
        assert_eq!(
            display(SRC, &r),
            "let b = bricks(uv, rows=rows)\n\nlet chip = fbm(uv) * 0.04\n(b + chip) |> round(0.01)"
        );
    }

    #[test]
    fn de_indent_and_re_indent_round_trip() {
        let r = body(SRC);
        let shown = display(SRC, &r);
        assert_eq!(reindent(&shown, &r.indent), SRC[r.start..r.end]);
        let (text, r2) = write(SRC, &r, &shown);
        assert_eq!(text, SRC);
        assert_eq!(r2, r);
        // And the other way: a shown text survives a write and a re-read.
        let edited = "let b = 1.0\n\n  (b)";
        let (text, r3) = write(SRC, &r, edited);
        assert_eq!(display(&text, &r3), edited);
        assert_eq!(body(&text), r3);
    }

    #[test]
    fn an_edit_changes_only_bytes_inside_the_body() {
        let r = body(SRC);
        let shown = display(SRC, &r).replace("0.04", "0.08") + "\nlet extra = 1";
        let (text, r2) = write(SRC, &r, &shown);
        assert_eq!(text[..r.start], SRC[..r.start]);
        assert_eq!(text[r2.end..], SRC[r.end..]);
        assert!(text[r2.start..r2.end].contains("    let chip = fbm(uv) * 0.08"));
        assert!(text[r2.start..r2.end].ends_with("\n    let extra = 1"));
        // The body's braces and the header are untouched.
        let header = &SRC[..SRC.find('{').unwrap() + 1];
        assert!(text.starts_with(header));
        assert!(text.ends_with("\n}\n\nout o = shape\n"));
    }

    #[test]
    fn cursor_maps_between_the_editor_and_the_file() {
        let r = body(SRC);
        let shown = display(SRC, &r);
        // Every shown offset maps to the file byte showing the same char.
        for (d, ch) in shown.char_indices() {
            let f = to_file(SRC, &r, d);
            assert_eq!(SRC[f..].chars().next(), Some(ch), "at {d}");
            assert_eq!(to_display(SRC, &r, f), d);
        }
        // The end of the shown text is the end of the region.
        assert_eq!(to_file(SRC, &r, shown.len()), r.end);
        assert_eq!(to_display(SRC, &r, r.end), shown.len());
        // Inside a hidden indent: the start of that line.
        let chip = SRC.find("    let chip").unwrap();
        let line = shown.find("let chip").unwrap();
        assert_eq!(to_display(SRC, &r, chip + 2), line);
        // Outside the region: clamped.
        assert_eq!(to_display(SRC, &r, 0), 0);
        assert_eq!(to_display(SRC, &r, SRC.len()), shown.len());
    }

    #[test]
    fn cursor_mapping_follows_typed_newlines() {
        let r = body(SRC);
        let mut shown = display(SRC, &r);
        let at = shown.find("let chip").unwrap();
        shown.insert_str(at, "let z = 2\n");
        let (text, r2) = write(SRC, &r, &shown);
        let after = at + "let z = 2\n".len();
        let f = to_file(&text, &r2, after);
        assert!(text[f..].starts_with("let chip"));
        assert_eq!(&text[f - 4..f], "    ");
    }

    #[test]
    fn diagnostics_inside_the_body_only() {
        let r = body(SRC);
        let chip = SRC.find("fbm").unwrap();
        let rows = SRC.find("rows: int").unwrap();
        let diags = vec![
            (chip..chip + 3, Severity::Error, "in body".to_string()),
            (rows..rows + 4, Severity::Error, "in header".to_string()),
            (0..SRC.len(), Severity::Warning, "everywhere".to_string()),
        ];
        let got = diags_in(SRC, &r, &diags);
        assert_eq!(got.len(), 1);
        let shown = display(SRC, &r);
        assert_eq!(&shown[got[0].0.clone()], "fbm");
        assert_eq!(got[0].2, "in body");
    }

    #[test]
    fn one_line_bodies_and_empty_bodies() {
        let t = "block f(a = 1) -> o { a * 2 }\n";
        let r = body(t);
        assert_eq!(&t[r.start..r.end], "a * 2");
        assert_eq!(display(t, &r), "a * 2");
        let t = "block f(a = 1) -> o {\n}\n";
        let r = body(t);
        assert_eq!(r.start, r.end);
        let (text, _) = write(t, &r, "a");
        assert_eq!(text, "block f(a = 1) -> o {\na\n}\n");
    }

    #[test]
    fn typing_in_the_node_editor_is_one_undo_step() {
        use crate::history::{History, Snapshot};
        use std::time::{Duration, Instant};
        let mut text = SRC.to_string();
        let mut r = body(&text);
        let mut shown = display(&text, &r);
        let mut d = shown.find("0.04").unwrap() + 4;
        let mut cursor = to_file(&text, &r, d);
        let mut history = History::default();
        let t0 = Instant::now();
        for (k, c) in "\nlet z = 1".chars().enumerate() {
            shown.insert(d, c);
            d += c.len_utf8();
            let (new, r2) = write(&text, &r, &shown);
            let after = to_file(&new, &r2, d);
            let before = Snapshot {
                text: text.clone(),
                cursor,
            };
            history.typed(
                before,
                &new,
                after,
                t0 + Duration::from_millis(k as u64 * 20),
            );
            (text, r, cursor) = (new, r2, after);
        }
        assert!(text.contains("* 0.04\n    let z = 1\n    (b + chip)"));
        let back = history.undo(Snapshot { text, cursor }).expect("one step");
        assert_eq!(back.state.text, SRC);
        assert!(!history.can_undo());
    }

    #[test]
    fn regions_follow_edits_made_elsewhere() {
        let r = body(SRC);
        // Before the region: it moves.
        let new = SRC.replacen("= 8", "= 12", 1);
        let s = shift(&r, SRC, &new).unwrap();
        assert_eq!(display(&new, &s), display(SRC, &r));
        // Inside: it grows.
        let new = SRC.replacen("0.04", "0.0400", 1);
        let s = shift(&r, SRC, &new).unwrap();
        assert_eq!(s.end, r.end + 2);
        // After: unchanged.
        let new = SRC.replacen("out o", "out oo", 1);
        assert_eq!(shift(&r, SRC, &new), Some(r.clone()));
        // Across the start: unknown.
        let new = format!("{}{}", &SRC[..r.start - 3], &SRC[r.start + 3..]);
        assert_eq!(shift(&r, SRC, &new), None);
    }

    #[test]
    fn the_panel_never_covers_the_node() {
        use egui::{Rect, pos2, vec2};
        let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 600.0));
        let size = vec2(400.0, 200.0);
        let at = |node: Rect| Rect::from_min_size(panel_pos(node, size, clip), size);
        let node = |x: f32, y: f32| Rect::from_min_size(pos2(x, y), vec2(160.0, 120.0));
        // Room below: under the node, left edges aligned.
        let n = node(100.0, 50.0);
        let p = at(n);
        assert_eq!(p.left(), n.left());
        assert!(p.top() > n.bottom());
        // A node near the bottom: above it.
        let n = node(100.0, 420.0);
        let p = at(n);
        assert!(p.bottom() < n.top(), "{p:?}");
        // A tall node on a short canvas: beside it, clear of the ports.
        let n = Rect::from_min_size(pos2(100.0, 150.0), vec2(160.0, 300.0));
        let p = at(n);
        assert!(p.left() > n.right() + 20.0, "{p:?}");
        // The same node at the right edge: on its left.
        let n = Rect::from_min_size(pos2(800.0, 150.0), vec2(160.0, 300.0));
        let p = at(n);
        assert!(p.right() < n.left(), "{p:?}");
        // Every placement stays inside the canvas and off the node.
        for x in (0..1000).step_by(70) {
            for y in (0..600).step_by(70) {
                let n = node(x as f32, y as f32);
                let p = at(n);
                assert!(clip.contains_rect(p), "{n:?} {p:?}");
                assert!(!p.intersects(n), "{n:?} {p:?}");
            }
        }
        // Nothing fits (a tiny canvas): still inside it.
        let small = Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 150.0));
        let p = panel_pos(node(10.0, 10.0), size, small);
        assert!(p.x >= 0.0 && p.y >= 0.0);
    }

    #[test]
    fn only_esc_or_a_click_elsewhere_closes_the_editor() {
        let stay = Frame::default();
        // Alt-tab: focus is gone but nothing asked to close.
        assert_eq!(stay.after(), After::Stay);
        let f = |g: fn(&mut Frame)| {
            let mut x = Frame::default();
            g(&mut x);
            x.after()
        };
        assert_eq!(f(|x| x.esc = true), After::Close);
        assert_eq!(f(|x| x.enter = true), After::Close);
        assert_eq!(f(|x| x.pressed_outside = true), After::Close);
        assert_eq!(f(|x| x.other_focused = true), After::Close);
        // The click that opened it is not a click elsewhere.
        let mut x = Frame {
            pressed_outside: true,
            settling: true,
            ..Frame::default()
        };
        assert_eq!(x.after(), After::Stay);
        x.esc = true;
        assert_eq!(x.after(), After::Close);
    }

    #[test]
    fn whole_statement_editors() {
        assert!(Kind::Statement.one_line());
        assert!(!Kind::Body.one_line() && !Kind::Item.one_line() && !Kind::Broken.one_line());
        // A statement region is shown as it is and written back in place.
        let at = SRC.find("out o").unwrap();
        let r = Region::plain(at, at + "out o = shape".len());
        assert_eq!(display(SRC, &r), "out o = shape");
        let (text, r2) = write(SRC, &r, "out oo = shape * 2.0");
        assert!(text.ends_with(
            "

out oo = shape * 2.0
"
        ));
        assert_eq!(display(&text, &r2), "out oo = shape * 2.0");
        // A whole block, multi-line.
        let b = SRC.find("block").unwrap();
        let end = SRC
            .find(
                "}
",
            )
            .unwrap()
            + 1;
        let r = Region::plain(b, end);
        let shown = display(SRC, &r);
        assert!(
            shown.starts_with("block shape(")
                && shown.ends_with(
                    "round(0.01)
}"
                )
        );
        let (text, _) = write(SRC, &r, &shown.replace("0.04", "0.05"));
        assert_eq!(text, SRC.replace("0.04", "0.05"));
    }

    #[test]
    fn broken_region_skips_attributes_that_parsed() {
        let src = "#[pos(1, 2)]\n  let b = (2 +\nout o = 1";
        let f = isoline_lang::parser::parse(src).file;
        let r = broken_region(src, &f.errors[0]);
        assert_eq!(&src[r.start..r.end], "let b = (2 +");
        let src = "let b = (2 +\nout o = 1";
        let f = isoline_lang::parser::parse(src).file;
        let r = broken_region(src, &f.errors[0]);
        assert_eq!(&src[r.start..r.end], "let b = (2 +");
        // Broken attributes are part of what needs fixing.
        let src = "#[pos(1, ]\nlet b = 2\nout o = b";
        let f = isoline_lang::parser::parse(src).file;
        let r = broken_region(src, &f.errors[0]);
        assert_eq!(&src[r.start..r.end], "#[pos(1, ]");
    }
}
