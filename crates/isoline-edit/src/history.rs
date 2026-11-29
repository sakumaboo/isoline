//! One undo/redo history for every edit to the buffer: param slider and
//! nudge edits, canvas wiring, `:fmt`, and typing in the code pane.
//!
//! Every step is a whole-text snapshot plus the cursor (a byte offset) at
//! that moment. The undo stack holds the text *before* each edit; undoing
//! pushes the current text onto the redo stack, and the reverse for redo.
//!
//! Typing is coalesced into one step. A run of typing ends when:
//! - the pause since the previous keystroke is [`TYPING_PAUSE`] or longer;
//! - the cursor moved since the previous keystroke (a click, arrows, …);
//! - typing switches between inserting and deleting text;
//! - any other edit, undo or redo happens in between;
//! - the editor leaves INSERT ([`History::end_typing`]).
//!
//! Timestamps are passed in, so the rules are testable without sleeping.

use std::time::{Duration, Instant};

/// Most undo steps kept; the oldest are dropped first.
pub const CAP: usize = 200;

/// A pause this long (or longer) between keystrokes starts a new step.
pub const TYPING_PAUSE: Duration = Duration::from_secs(1);

/// The label of a coalesced typing step.
pub const TYPING: &str = "typing";

/// The buffer at one point in time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub text: String,
    /// Byte offset of the cursor in `text`.
    pub cursor: usize,
}

#[derive(Clone, Debug)]
struct Step {
    state: Snapshot,
    /// What the edit did, e.g. "connected a → b"; shown on undo / redo.
    label: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TypingKind {
    Insert,
    Delete,
}

/// The typing run that the top undo step is still collecting.
#[derive(Clone, Copy, Debug)]
struct Run {
    /// Cursor after the last keystroke of the run.
    cursor: usize,
    at: Instant,
    kind: TypingKind,
}

/// The result of an undo or redo: the state to restore and its label.
#[derive(Debug, PartialEq, Eq)]
pub struct Restored {
    pub state: Snapshot,
    pub label: Option<String>,
}

#[derive(Debug)]
pub struct History {
    undo: Vec<Step>,
    redo: Vec<Step>,
    run: Option<Run>,
    cap: usize,
}

impl Default for History {
    fn default() -> History {
        History::with_cap(CAP)
    }
}

impl History {
    pub fn with_cap(cap: usize) -> History {
        History {
            undo: Vec::new(),
            redo: Vec::new(),
            run: None,
            cap: cap.max(1),
        }
    }

    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.run = None;
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    /// The newest undo step's label: what the last change did.
    pub fn label(&self) -> Option<&str> {
        self.undo.last()?.label.as_deref()
    }

    #[cfg(test)]
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Record an edit (not typing): `before` is the buffer just before it.
    /// Ends any typing run and clears the redo stack. A `before` equal to
    /// the newest undo step is skipped, so repeated checkpoints of an
    /// unchanged buffer make one step.
    pub fn record(&mut self, before: Snapshot, label: Option<String>) {
        self.run = None;
        if self
            .undo
            .last()
            .is_some_and(|s| s.state.text == before.text)
        {
            return;
        }
        self.push(Step {
            state: before,
            label,
        });
    }

    /// Relabel the newest undo step, as a gesture that is one step goes on
    /// ("set base.freq = 7", then "= 8", #141).
    pub fn relabel(&mut self, label: String) {
        if let Some(s) = self.undo.last_mut() {
            s.label = Some(label);
        }
    }

    /// Record a keystroke's edit in the code pane: `before` is the buffer
    /// before it, `after_text` / `after_cursor` the buffer after it. Joins
    /// the open typing run when the rules in the module docs allow.
    pub fn typed(&mut self, before: Snapshot, after_text: &str, after_cursor: usize, now: Instant) {
        let kind = if after_text.len() < before.text.len() {
            TypingKind::Delete
        } else {
            TypingKind::Insert
        };
        let joins = self.run.is_some_and(|r| {
            r.kind == kind
                && r.cursor == before.cursor
                && now.saturating_duration_since(r.at) < TYPING_PAUSE
        });
        if !joins {
            self.push(Step {
                state: before,
                label: Some(TYPING.into()),
            });
        }
        self.run = Some(Run {
            cursor: after_cursor,
            at: now,
            kind,
        });
    }

    /// Close the typing run, so the next keystroke starts a new step.
    pub fn end_typing(&mut self) {
        self.run = None;
    }

    /// Step back from `current`; `None` when there is nothing to undo.
    pub fn undo(&mut self, current: Snapshot) -> Option<Restored> {
        self.run = None;
        let step = self.undo.pop()?;
        self.redo.push(Step {
            state: current,
            label: step.label.clone(),
        });
        Some(Restored {
            state: step.state,
            label: step.label,
        })
    }

    /// Step forward from `current`; `None` when there is nothing to redo.
    pub fn redo(&mut self, current: Snapshot) -> Option<Restored> {
        self.run = None;
        let step = self.redo.pop()?;
        self.undo.push(Step {
            state: current,
            label: step.label.clone(),
        });
        Some(Restored {
            state: step.state,
            label: step.label,
        })
    }

    fn push(&mut self, step: Step) {
        self.redo.clear();
        self.undo.push(step);
        if self.undo.len() > self.cap {
            let extra = self.undo.len() - self.cap;
            self.undo.drain(..extra);
        }
    }
}

/// `cursor` clamped into `text` and moved back onto a char boundary.
pub fn clamp_cursor(text: &str, cursor: usize) -> usize {
    let mut c = cursor.min(text.len());
    while !text.is_char_boundary(c) {
        c -= 1;
    }
    c
}

/// Byte offset `at` of `old` carried to `new` across one local edit, such
/// as a value widget rewriting a literal (#171): text before the changed
/// run keeps its offset, text after it moves with it, and an offset inside
/// it stays inside the new run. The changed run is what lies between the
/// common prefix and the common suffix.
pub fn map_cursor(old: &str, new: &str, at: usize) -> usize {
    let at = clamp_cursor(old, at);
    let (o, n) = (old.as_bytes(), new.as_bytes());
    let mut pre = o.iter().zip(n).take_while(|(a, b)| a == b).count();
    while !old.is_char_boundary(pre) {
        pre -= 1;
    }
    let room = o.len().min(n.len()) - pre;
    let mut suf = (o.iter().rev().zip(n.iter().rev()))
        .take(room)
        .take_while(|(a, b)| a == b)
        .count();
    while !old.is_char_boundary(o.len() - suf) {
        suf -= 1;
    }
    let mapped = if at <= pre {
        at
    } else if at >= o.len() - suf {
        at - (o.len() - suf) + (n.len() - suf)
    } else {
        at.min(n.len() - suf)
    };
    clamp_cursor(new, mapped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_cursor_follows_a_local_edit() {
        let old = "let a = uv.x\nlet b = a - 0.4\nout o = b\n";
        let new = "let a = uv.x\nlet b = a - -0.15\nout o = b\n";
        let next = old.find("out").unwrap();
        // After the edit: moves with the text. Before it: stays.
        assert_eq!(map_cursor(old, new, next), new.find("out").unwrap());
        assert_eq!(map_cursor(old, new, 4), 4);
        assert_eq!(map_cursor(old, new, old.len()), new.len());
        // Inside the edited literal: stays inside it.
        let lit = old.find("0.4").unwrap();
        let m = map_cursor(old, new, lit + 2);
        assert!((lit..=new.find("\nout").unwrap()).contains(&m), "{m}");
        // Shorter and longer edits, and multi-byte text around them.
        assert_eq!(map_cursor("é 10 é", "é 9 é", 6), 5);
        assert_eq!(map_cursor("é 9 é", "é 10 é", 5), 6);
        assert_eq!(map_cursor("ab", "ab", 9), 2);
    }

    fn snap(text: &str, cursor: usize) -> Snapshot {
        Snapshot {
            text: text.into(),
            cursor,
        }
    }

    fn label(r: &Option<Restored>) -> Option<&str> {
        r.as_ref().and_then(|r| r.label.as_deref())
    }

    fn text(r: &Option<Restored>) -> &str {
        &r.as_ref().unwrap().state.text
    }

    #[test]
    fn undo_then_redo_walks_back_and_forward() {
        let mut h = History::default();
        h.record(snap("a", 0), Some("one".into()));
        h.record(snap("ab", 1), Some("two".into()));
        // Buffer is now "abc".
        let r = h.undo(snap("abc", 2));
        assert_eq!((text(&r), label(&r)), ("ab", Some("two")));
        let r = h.undo(snap("ab", 1));
        assert_eq!((text(&r), label(&r)), ("a", Some("one")));
        assert!(h.undo(snap("a", 0)).is_none());
        let r = h.redo(snap("a", 0));
        assert_eq!((text(&r), label(&r)), ("ab", Some("one")));
        let r = h.redo(snap("ab", 1));
        assert_eq!((text(&r), label(&r)), ("abc", Some("two")));
        assert!(h.redo(snap("abc", 2)).is_none());
        assert!(h.can_undo());
    }

    #[test]
    fn a_new_edit_clears_redo() {
        let mut h = History::default();
        h.record(snap("a", 0), None);
        h.undo(snap("ab", 0));
        assert!(h.can_redo());
        h.record(snap("a", 0), Some("other".into()));
        assert!(!h.can_redo());
        // Typing is a new edit too.
        h.undo(snap("ax", 0));
        assert!(h.can_redo());
        h.typed(snap("a", 1), "ay", 2, Instant::now());
        assert!(!h.can_redo());
    }

    #[test]
    fn repeated_checkpoints_of_the_same_text_make_one_step() {
        let mut h = History::default();
        h.record(snap("a", 0), None);
        h.record(snap("a", 0), None);
        h.undo(snap("b", 0));
        assert!(!h.can_undo());
    }

    #[test]
    fn the_cap_drops_the_oldest_steps() {
        let mut h = History::with_cap(3);
        for i in 0..5 {
            h.record(snap(&i.to_string(), 0), None);
        }
        let mut seen = Vec::new();
        let mut cur = snap("5", 0);
        while let Some(r) = h.undo(cur.clone()) {
            seen.push(r.state.text.clone());
            cur = r.state;
        }
        assert_eq!(seen, ["4", "3", "2"]);
        assert_eq!(History::default().cap, CAP);
    }

    #[test]
    fn consecutive_typing_is_one_step() {
        let mut h = History::default();
        let t = Instant::now();
        h.typed(snap("", 0), "h", 1, t);
        h.typed(snap("h", 1), "hi", 2, t + Duration::from_millis(300));
        h.typed(snap("hi", 2), "hi!", 3, t + Duration::from_millis(900));
        let r = h.undo(snap("hi!", 3));
        assert_eq!((text(&r), label(&r)), ("", Some(TYPING)));
        assert!(!h.can_undo());
    }

    #[test]
    fn a_pause_breaks_typing() {
        let mut h = History::default();
        let t = Instant::now();
        h.typed(snap("", 0), "a", 1, t);
        h.typed(snap("a", 1), "ab", 2, t + TYPING_PAUSE);
        assert_eq!(text(&h.undo(snap("ab", 2))), "a");
        assert_eq!(text(&h.undo(snap("a", 1))), "");
    }

    #[test]
    fn a_cursor_jump_breaks_typing() {
        let mut h = History::default();
        let t = Instant::now();
        h.typed(snap("xy", 1), "xay", 2, t);
        // Cursor moved to the end before the next keystroke.
        h.typed(snap("xay", 3), "xayb", 4, t + Duration::from_millis(10));
        assert_eq!(text(&h.undo(snap("xayb", 4))), "xay");
        assert_eq!(text(&h.undo(snap("xay", 2))), "xy");
    }

    #[test]
    fn switching_between_insert_and_delete_breaks_typing() {
        let mut h = History::default();
        let t = Instant::now();
        h.typed(snap("", 0), "a", 1, t);
        h.typed(snap("a", 1), "ab", 2, t);
        h.typed(snap("ab", 2), "a", 1, t);
        h.typed(snap("a", 1), "", 0, t);
        assert_eq!(text(&h.undo(snap("", 0))), "ab");
        assert_eq!(text(&h.undo(snap("ab", 2))), "");
        assert!(!h.can_undo());
    }

    #[test]
    fn other_edits_and_leaving_insert_break_typing() {
        let mut h = History::default();
        let t = Instant::now();
        h.typed(snap("", 0), "a", 1, t);
        h.record(snap("a", 1), Some("fmt".into()));
        h.typed(snap("a ", 1), "ab ", 2, t);
        h.end_typing();
        h.typed(snap("ab ", 2), "abc ", 3, t);
        let labels: Vec<_> = std::iter::from_fn(|| h.undo(snap("", 0)).map(|r| r.label))
            .flatten()
            .collect();
        assert_eq!(labels, [TYPING, TYPING, "fmt", TYPING]);
    }

    #[test]
    fn undo_breaks_typing() {
        let mut h = History::default();
        let t = Instant::now();
        h.typed(snap("", 0), "a", 1, t);
        h.undo(snap("a", 1));
        h.typed(snap("", 0), "b", 1, t);
        h.typed(snap("b", 1), "bc", 2, t);
        assert_eq!(text(&h.undo(snap("bc", 2))), "");
        assert!(!h.can_undo());
    }

    #[test]
    fn cursors_are_restored_with_their_text() {
        let mut h = History::default();
        let t = Instant::now();
        h.typed(snap("ab", 1), "aXb", 2, t);
        let r = h.undo(snap("aXb", 2)).unwrap();
        assert_eq!(r.state, snap("ab", 1));
        let r = h.redo(snap("ab", 1)).unwrap();
        assert_eq!(r.state, snap("aXb", 2));
    }

    #[test]
    fn clamp_cursor_lands_on_a_char_boundary() {
        assert_eq!(clamp_cursor("aé", 2), 1);
        assert_eq!(clamp_cursor("aé", 3), 3);
        assert_eq!(clamp_cursor("ab", 9), 2);
    }
}
