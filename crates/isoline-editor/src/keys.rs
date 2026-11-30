//! Splitting one frame's input where the editor changes mode (#27).
//!
//! egui hands over every input event of a frame at once. When a key that
//! enters INSERT (`i`, Enter) arrives together with the text typed after it,
//! the events after the mode key belong to INSERT, not NORMAL. Interpreting
//! them as NORMAL commands drops them (and `ij` would move the param cursor).
//!
//! [`split_normal`] stops NORMAL handling at the mode key and returns the rest
//! of the frame. The events up to the next *barrier* go back to egui's queue
//! so the code pane's `TextEdit`, focused in the same frame, types them
//! through the usual path. That way they reach the shared history and
//! coalesce with the typing that follows. The barrier and everything after
//! it are replayed next frame through [`split_insert`], so the order of the
//! input is kept.
//!
//! A barrier is an event that must run *after* the typed text has been
//! applied, but which egui would otherwise handle out of order. Escape is
//! applied by egui's focus handling at the start of a frame, before any
//! widget runs. Undo and redo are consumed before the `TextEdit` runs.
//! Ctrl+` (the INSERT toggle, #44) leaves INSERT like Escape. Copy, cut
//! and paste act on the cursor before the `TextEdit` moves it, so the keys
//! that move the cursor must be applied first (the line clipboard, #44).
//!
//! The `:` command line (#39, merged into #44) uses the same split: NORMAL
//! hands the rest of the frame to whichever text field took the keyboard.
//!
//! The functions here are pure, so the splitting is tested with synthetic
//! event lists.

use egui::{Event, Key, Modifiers};

/// What NORMAL mode did with one input event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Normal {
    /// Handled as a NORMAL command: drop the event.
    Done,
    /// Not a NORMAL key: leave the event in egui's queue for other widgets.
    Keep,
    /// Handled, and a text field now has the keyboard (INSERT, or the `:`
    /// command line): the rest of the frame is its input.
    Insert,
}

/// One NORMAL-mode frame, split at the key that entered INSERT.
#[derive(Debug, Default, PartialEq)]
pub struct Split {
    /// Events NORMAL mode left for other widgets, in order.
    pub keep: Vec<Event>,
    /// Events typed after the mode key, up to the first barrier. They go to
    /// the code pane this frame.
    pub insert: Vec<Event>,
    /// The first barrier after the mode key and everything after it, to be
    /// replayed next frame.
    pub later: Vec<Event>,
}

/// Runs `normal` over a NORMAL-mode frame, one event at a time, until it
/// reports [`Normal::Insert`]. A text event holding several characters is
/// split, so `normal` always sees one character per [`Event::Text`], and the
/// characters after the mode key stay INSERT text.
pub fn split_normal(events: Vec<Event>, mut normal: impl FnMut(&Event) -> Normal) -> Split {
    let mut split = Split::default();
    let mut events = events.into_iter();
    let mut tail = Vec::new();
    'outer: for e in events.by_ref() {
        if let Event::Text(t) = &e {
            for (i, c) in t.char_indices() {
                let one = Event::Text(c.to_string());
                match normal(&one) {
                    Normal::Done => {}
                    Normal::Keep => split.keep.push(one),
                    Normal::Insert => {
                        let rest = &t[i + c.len_utf8()..];
                        if !rest.is_empty() {
                            tail.push(Event::Text(rest.to_owned()));
                        }
                        break 'outer;
                    }
                }
            }
            continue;
        }
        match normal(&e) {
            Normal::Done => {}
            Normal::Keep => split.keep.push(e),
            Normal::Insert => break,
        }
    }
    tail.extend(events);
    (split.insert, split.later) = until_barrier(tail, 0);
    split
}

/// INSERT input left over from an earlier frame, plus this frame's events.
#[derive(Debug, PartialEq)]
pub enum Replay {
    /// It starts with Escape: leave INSERT, then handle these as NORMAL.
    Leave(Vec<Event>),
    /// It starts with Ctrl+` (#44): back to NORMAL like Escape, but a node
    /// editor stays open and the code pane closes ([`toggle_off`]). Then
    /// handle these as NORMAL.
    Toggle(Vec<Event>),
    /// Type `now` this frame and replay `later` next frame.
    Type { now: Vec<Event>, later: Vec<Event> },
}

/// Splits replayed input in INSERT mode. Each frame handles one segment:
/// a leading Escape or Ctrl+` leaves INSERT, and otherwise the input runs up
/// to the next barrier. A leading undo or redo belongs to this frame's
/// segment.
///
/// A live INSERT frame holding a Ctrl+` goes through here too, so text typed
/// before the toggle in that frame is typed before it acts.
pub fn split_insert(mut events: Vec<Event>) -> Replay {
    if events.first().is_some_and(is_escape) {
        events.remove(0);
        return Replay::Leave(events);
    }
    if events.first().is_some_and(is_toggle) {
        events.remove(0);
        return Replay::Toggle(events);
    }
    let (now, later) = until_barrier(events, 1);
    Replay::Type { now, later }
}

/// The events before the first barrier at index `from` or later, and the rest.
fn until_barrier(mut events: Vec<Event>, from: usize) -> (Vec<Event>, Vec<Event>) {
    let at = events
        .iter()
        .skip(from)
        .position(is_barrier)
        .map_or(events.len(), |i| i + from);
    let later = events.split_off(at);
    (events, later)
}

pub fn is_escape(e: &Event) -> bool {
    matches!(
        e,
        Event::Key {
            key: Key::Escape,
            pressed: true,
            modifiers,
            ..
        } if modifiers.is_none()
    )
}

/// Escape, Ctrl+`, copy / cut / paste, or an undo / redo shortcut
/// (Ctrl+Z, Ctrl+Shift+Z, Ctrl+Y).
fn is_barrier(e: &Event) -> bool {
    is_escape(e) || is_toggle(e) || is_clip(e) || history_key(e).is_some()
}

/// A clipboard event: copy, cut or paste.
fn is_clip(e: &Event) -> bool {
    matches!(e, Event::Copy | Event::Cut | Event::Paste(_))
}

/// Whether a live INSERT frame must be split like replayed input
/// ([`split_insert`]): it holds a Ctrl+`, or a copy, cut or paste comes
/// after other keys (an arrow, say) that must move the cursor first.
pub fn needs_split(events: &[Event]) -> bool {
    let mut typed = false;
    for e in events {
        if is_toggle(e) || (typed && is_clip(e)) {
            return true;
        }
        typed |= matches!(e, Event::Key { pressed: true, .. } | Event::Text(_));
    }
    false
}

/// Ctrl+` or Ctrl+~, which toggles INSERT and NORMAL (#44). egui reports
/// both as [`Key::Backtick`] with Ctrl (Ctrl+~ with Shift too, as `~` has no
/// key of its own and egui-winit falls back to the physical key); no text
/// event comes with them while Ctrl is held.
pub fn is_toggle(e: &Event) -> bool {
    matches!(
        e,
        Event::Key {
            key: Key::Backtick,
            pressed: true,
            modifiers,
            ..
        } if modifiers.command && !modifiers.alt
    )
}

/// What Ctrl+` does besides leaving INSERT (#194).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToggleOff {
    /// Typing in a node editor: it stays open, paused until `i` or Ctrl+`.
    PauseNodeEditor,
    /// Typing in the code pane: it closes, like a terminal toggle.
    CloseCodePane,
}

/// Ctrl+` from INSERT toggles the field it was typing in: a node editor
/// pauses and stays open, the code pane closes. Escape closes neither.
pub fn toggle_off(node_editor_open: bool) -> ToggleOff {
    if node_editor_open {
        ToggleOff::PauseNodeEditor
    } else {
        ToggleOff::CloseCodePane
    }
}

/// An undo or redo shortcut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryKey {
    Undo,
    Redo,
}

/// Splits a NORMAL-mode frame just after the first plain Tab press, which
/// may open the add-node palette (#13). The Tab and what came before it are
/// handled this frame; the rest is replayed next frame, when the palette's
/// text field has the keyboard, so keys typed after Tab are neither run as
/// NORMAL commands nor lost. Without a Tab, nothing is deferred.
pub fn split_at_tab(mut events: Vec<Event>) -> (Vec<Event>, Vec<Event>) {
    let tab = events.iter().position(|e| {
        matches!(
            e,
            Event::Key {
                key: Key::Tab,
                pressed: true,
                modifiers,
                ..
            } if modifiers.is_none()
        )
    });
    match tab {
        Some(t) => {
            let later = events.split_off(t + 1);
            (events, later)
        }
        None => (events, Vec::new()),
    }
}

/// A key the completion popup (#57) handles while it is open: ↑ / ↓ move,
/// Tab / Enter accept, Esc closes. Unmodified only.
pub fn is_popup_key(e: &Event) -> bool {
    matches!(
        e,
        Event::Key {
            key: Key::ArrowUp | Key::ArrowDown | Key::Tab | Key::Enter | Key::Escape,
            pressed: true,
            modifiers,
            ..
        } if modifiers.is_none()
    )
}

/// Splits a live INSERT frame for the completion popup (#57): a popup key
/// typed after keys that change the word (text, Backspace, Ctrl+Space, …)
/// in the same frame waits a frame, with everything after it. Then `fb`
/// and Enter in one frame accepts from the list `fb` filters (or opens),
/// as it does when typed slowly, instead of acting on the list before
/// `fb`. Popup keys at the front of the frame act at once.
pub fn split_at_popup_key(mut events: Vec<Event>) -> (Vec<Event>, Vec<Event>) {
    let mut typed = false;
    for (k, e) in events.iter().enumerate() {
        if is_popup_key(e) {
            if typed {
                let later = events.split_off(k);
                return (events, later);
            }
            continue;
        }
        typed |= matches!(e, Event::Text(_) | Event::Key { pressed: true, .. });
    }
    (events, Vec::new())
}

/// Whether `e` presses undo (Ctrl+Z) or redo (Ctrl+Shift+Z, Ctrl+Y), as
/// `consume_key(Modifiers::COMMAND, …)` would match them.
pub fn history_key(e: &Event) -> Option<HistoryKey> {
    let Event::Key {
        key,
        pressed: true,
        modifiers,
        ..
    } = e
    else {
        return None;
    };
    if !modifiers.matches_logically(Modifiers::COMMAND) {
        return None;
    }
    match key {
        Key::Z if modifiers.shift => Some(HistoryKey::Redo),
        Key::Z => Some(HistoryKey::Undo),
        Key::Y => Some(HistoryKey::Redo),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use egui::{Context, Id, RawInput};

    use super::*;
    use crate::history::{History, Snapshot};

    fn key(key: Key) -> Event {
        key_with(key, Modifiers::NONE)
    }

    fn key_with(key: Key, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    fn text(t: &str) -> Event {
        Event::Text(t.into())
    }

    #[test]
    fn keys_after_a_tab_wait_for_the_palette() {
        let (now, later) =
            split_at_tab(vec![text("j"), key(Key::Tab), text("fbm"), key(Key::Enter)]);
        assert_eq!(now, vec![text("j"), key(Key::Tab)]);
        assert_eq!(later, vec![text("fbm"), key(Key::Enter)]);
        // Shift+Tab is not the palette key; no Tab, nothing deferred.
        let shift_tab = key_with(Key::Tab, Modifiers::SHIFT);
        let (now, later) = split_at_tab(vec![shift_tab.clone(), text("x")]);
        assert_eq!(now, vec![shift_tab, text("x")]);
        assert!(later.is_empty());
    }

    fn ctrl(k: Key) -> Event {
        key_with(k, Modifiers::COMMAND)
    }

    /// NORMAL mode as the editor has it: `i` and Enter enter INSERT, other
    /// letters are commands, other keys are left for the widgets.
    fn vim(seen: &mut Vec<Event>) -> impl FnMut(&Event) -> Normal + '_ {
        |e| {
            seen.push(e.clone());
            match e {
                Event::Text(t) if t == "i" => Normal::Insert,
                Event::Text(_) => Normal::Done,
                Event::Key {
                    key: Key::Enter, ..
                } => Normal::Insert,
                _ => Normal::Keep,
            }
        }
    }

    #[test]
    fn text_after_i_is_insert_input() {
        let mut seen = Vec::new();
        let split = split_normal(
            vec![key(Key::I), text("i"), key(Key::X), text("x")],
            vim(&mut seen),
        );
        assert_eq!(split.keep, vec![key(Key::I)]);
        assert_eq!(split.insert, vec![key(Key::X), text("x")]);
        assert!(split.later.is_empty());
        // NORMAL never saw the `x`: it is not run as a command.
        assert_eq!(seen, vec![key(Key::I), text("i")]);
    }

    #[test]
    fn mode_key_is_never_insert_input() {
        let split = split_normal(vec![text("i")], vim(&mut Vec::new()));
        assert_eq!(split, Split::default());
    }

    #[test]
    fn text_event_with_several_chars_splits_at_i() {
        // `j` before `i` is a NORMAL command; `jk` after it is text.
        let mut seen = Vec::new();
        let split = split_normal(vec![text("jijk")], vim(&mut seen));
        assert_eq!(split.insert, vec![text("jk")]);
        assert_eq!(seen, vec![text("j"), text("i")]);
    }

    #[test]
    fn enter_enters_insert_and_keeps_the_text_after_it() {
        let split = split_normal(
            vec![key(Key::Enter), text("a"), key(Key::Enter), text("b")],
            vim(&mut Vec::new()),
        );
        // The first Enter is the mode key; the second one is a newline.
        assert_eq!(split.insert, vec![text("a"), key(Key::Enter), text("b")]);
    }

    #[test]
    fn without_a_mode_key_everything_is_normal() {
        let mut seen = Vec::new();
        let split = split_normal(
            vec![text("jk"), key(Key::Tab), key(Key::Escape)],
            vim(&mut seen),
        );
        assert_eq!(split.keep, vec![key(Key::Tab), key(Key::Escape)]);
        assert!(split.insert.is_empty() && split.later.is_empty());
        assert_eq!(seen.len(), 4);
    }

    #[test]
    fn escape_after_the_text_is_replayed_and_leaves_insert() {
        let split = split_normal(
            vec![text("i"), text("x"), key(Key::Escape), text("j")],
            vim(&mut Vec::new()),
        );
        assert_eq!(split.insert, vec![text("x")]);
        assert_eq!(split.later, vec![key(Key::Escape), text("j")]);
        // Next frame: Escape leaves INSERT; `j` is a NORMAL command again.
        assert_eq!(split_insert(split.later), Replay::Leave(vec![text("j")]));
    }

    #[test]
    fn undo_after_the_text_runs_after_it() {
        let split = split_normal(
            vec![text("i"), text("x"), ctrl(Key::Z), text("y")],
            vim(&mut Vec::new()),
        );
        assert_eq!(split.insert, vec![text("x")]);
        assert_eq!(split.later, vec![ctrl(Key::Z), text("y")]);
        // Next frame: the undo goes with the text after it.
        assert_eq!(
            split_insert(split.later),
            Replay::Type {
                now: vec![ctrl(Key::Z), text("y")],
                later: vec![],
            }
        );
    }

    #[test]
    fn replay_handles_one_segment_per_frame() {
        let replay = vec![
            ctrl(Key::Z),
            text("y"),
            ctrl(Key::Y),
            key(Key::Escape),
            text("k"),
        ];
        let Replay::Type { now, later } = split_insert(replay) else {
            panic!("expected typing");
        };
        assert_eq!(now, vec![ctrl(Key::Z), text("y")]);
        let Replay::Type { now, later } = split_insert(later) else {
            panic!("expected typing");
        };
        assert_eq!(now, vec![ctrl(Key::Y)]);
        assert_eq!(split_insert(later), Replay::Leave(vec![text("k")]));
    }

    fn toggle() -> Event {
        ctrl(Key::Backtick)
    }

    #[test]
    fn ctrl_backtick_and_ctrl_tilde_toggle() {
        assert!(is_toggle(&toggle()));
        // Ctrl+~ is Ctrl+Shift+` on a US keyboard.
        assert!(is_toggle(&key_with(
            Key::Backtick,
            Modifiers::COMMAND | Modifiers::SHIFT
        )));
        assert!(!is_toggle(&key(Key::Backtick)));
        assert!(!is_toggle(&key_with(
            Key::Backtick,
            Modifiers::COMMAND | Modifiers::ALT
        )));
        assert!(!is_toggle(&ctrl(Key::Z)));
    }

    /// #194: Ctrl+` from INSERT closes the code pane it was typing in, but
    /// only pauses a node editor.
    #[test]
    fn toggle_off_closes_the_code_pane_but_pauses_a_node_editor() {
        assert_eq!(toggle_off(false), ToggleOff::CloseCodePane);
        assert_eq!(toggle_off(true), ToggleOff::PauseNodeEditor);
    }

    /// NORMAL as the editor has it, with Ctrl+` entering INSERT too.
    fn vim_toggle(e: &Event) -> Normal {
        if is_toggle(e) {
            Normal::Insert
        } else {
            vim(&mut Vec::new())(e)
        }
    }

    #[test]
    fn text_after_the_toggle_is_insert_input() {
        let split = split_normal(vec![text("j"), toggle(), text("ab")], vim_toggle);
        assert_eq!(split.insert, vec![text("ab")]);
        assert!(split.later.is_empty());
    }

    #[test]
    fn toggle_in_insert_waits_for_the_text_before_it() {
        // A live INSERT frame: `ab` is typed, then the toggle leaves INSERT
        // next frame and `j` is a NORMAL command.
        let Replay::Type { now, later } = split_insert(vec![text("ab"), toggle(), text("j")])
        else {
            panic!("expected typing");
        };
        assert_eq!(now, vec![text("ab")]);
        assert_eq!(split_insert(later), Replay::Toggle(vec![text("j")]));
        // On its own, it leaves at once.
        assert_eq!(split_insert(vec![toggle()]), Replay::Toggle(vec![]));
    }

    #[test]
    fn toggle_typed_after_i_is_replayed() {
        let split = split_normal(vec![text("i"), text("x"), toggle(), text("k")], vim_toggle);
        assert_eq!(split.insert, vec![text("x")]);
        assert_eq!(split.later, vec![toggle(), text("k")]);
    }

    /// NORMAL with `:` opening the command line (#39): it hands over the
    /// keyboard like `i` does.
    #[test]
    fn text_after_colon_goes_to_the_command_line() {
        let mut normal = |e: &Event| match e {
            Event::Text(t) if t == ":" => Normal::Insert,
            Event::Text(_) => Normal::Done,
            _ => Normal::Keep,
        };
        let split = split_normal(vec![text(":wq"), key(Key::Enter)], &mut normal);
        assert_eq!(split.insert, vec![text("wq"), key(Key::Enter)]);
        // `j` before the `:` is still a NORMAL command; Escape after the
        // command waits a frame, so it closes the command line after `w`.
        let split = split_normal(
            vec![text("j"), text(":"), text("w"), key(Key::Escape)],
            &mut normal,
        );
        assert_eq!(split.insert, vec![text("w")]);
        assert_eq!(split.later, vec![key(Key::Escape)]);
    }

    #[test]
    fn a_paste_after_an_arrow_waits_for_the_cursor() {
        let up = key(Key::ArrowUp);
        let frame = vec![up.clone(), Event::Cut, text("x")];
        assert!(needs_split(&frame));
        let Replay::Type { now, later } = split_insert(frame) else {
            panic!("expected typing");
        };
        assert_eq!(now, vec![up]);
        // Next frame the cut leads its own segment, with the text after it.
        assert_eq!(
            split_insert(later),
            Replay::Type {
                now: vec![Event::Cut, text("x")],
                later: vec![],
            }
        );
        // A leading clipboard event, or none, needs no split.
        assert!(!needs_split(&[Event::Copy, text("x")]));
        assert!(!needs_split(&[text("x"), key(Key::ArrowUp)]));
        assert!(needs_split(&[text("x"), toggle()]));
    }

    #[test]
    fn popup_keys_wait_for_the_typing_before_them() {
        // `fb` then Enter in one frame: Enter (and what follows) waits.
        let (now, later) =
            split_at_popup_key(vec![key(Key::F), text("fb"), key(Key::Enter), text("x")]);
        assert_eq!(now, vec![key(Key::F), text("fb")]);
        assert_eq!(later, vec![key(Key::Enter), text("x")]);
        // Ctrl+Space then ↓: the ↓ moves in the list it opens.
        let space = ctrl(Key::Space);
        let (now, later) = split_at_popup_key(vec![space.clone(), key(Key::ArrowDown)]);
        assert_eq!(now, vec![space]);
        assert_eq!(later, vec![key(Key::ArrowDown)]);
        // Popup keys first act at once, typing after them included.
        let frame = vec![key(Key::ArrowDown), key(Key::Tab), text("a")];
        assert_eq!(split_at_popup_key(frame.clone()), (frame, vec![]));
        // Backspace changes the word too; Shift+Tab is not a popup key.
        let bs = key(Key::Backspace);
        let (now, later) = split_at_popup_key(vec![bs.clone(), key(Key::Escape)]);
        assert_eq!((now, later), (vec![bs], vec![key(Key::Escape)]));
        assert!(!is_popup_key(&key_with(Key::Tab, Modifiers::SHIFT)));
        assert!(is_popup_key(&key(Key::Escape)));
    }

    #[test]
    fn history_keys() {
        assert_eq!(history_key(&ctrl(Key::Z)), Some(HistoryKey::Undo));
        assert_eq!(
            history_key(&key_with(Key::Z, Modifiers::COMMAND | Modifiers::SHIFT)),
            Some(HistoryKey::Redo)
        );
        assert_eq!(history_key(&ctrl(Key::Y)), Some(HistoryKey::Redo));
        assert_eq!(history_key(&key(Key::Z)), None);
        assert_eq!(history_key(&ctrl(Key::R)), None);
    }

    /// One frame of a code pane like the editor's: a focused multiline
    /// `TextEdit` whose edits are recorded as typing.
    fn type_frame(
        ctx: &Context,
        events: Vec<Event>,
        text: &mut String,
        history: &mut History,
        cursor: &mut usize,
        now: Instant,
        mut normal: Option<&mut dyn FnMut(&Event) -> Normal>,
    ) {
        let id = Id::unique("code");
        let input = RawInput {
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            if let Some(normal) = normal.as_mut() {
                let events = ui.ctx().input_mut(|i| std::mem::take(&mut i.events));
                let split = split_normal(events, &mut **normal);
                assert!(split.later.is_empty());
                ui.ctx().input_mut(|i| {
                    i.events = split.keep.into_iter().chain(split.insert).collect();
                });
            }
            ui.memory_mut(|m| m.request_focus(id));
            let before = text.clone();
            let out = egui::TextEdit::multiline(text).id(id).show(ui);
            let before = Snapshot {
                text: before,
                cursor: *cursor,
            };
            if let Some(r) = out.cursor_range {
                *cursor = usize::from(r.primary.index);
            }
            if *text != before.text {
                history.typed(before, text, *cursor, now);
            }
        });
        // Headless: nothing uploads the font atlas.
        out.textures_delta.clear();
    }

    #[test]
    fn text_after_i_coalesces_with_the_typing_after_it() {
        let ctx = Context::default();
        let mut buf = String::new();
        let mut history = History::default();
        let t0 = Instant::now();
        let mut cursor = 0;
        let mut seen = Vec::new();
        let mut normal = vim(&mut seen);
        // Frame 1: `i` and `x` together; frame 2: `y`.
        type_frame(
            &ctx,
            vec![key(Key::I), text("i"), key(Key::X), text("x")],
            &mut buf,
            &mut history,
            &mut cursor,
            t0,
            Some(&mut normal),
        );
        assert_eq!(buf, "x");
        type_frame(
            &ctx,
            vec![key(Key::Y), text("y")],
            &mut buf,
            &mut history,
            &mut cursor,
            t0 + Duration::from_millis(50),
            None,
        );
        assert_eq!(buf, "xy");
        // One undo step takes back both keystrokes.
        let current = Snapshot {
            text: buf.clone(),
            cursor: 2,
        };
        let r = history.undo(current).expect("one step");
        assert_eq!(r.state.text, "");
        assert!(!history.can_undo());
    }
}
