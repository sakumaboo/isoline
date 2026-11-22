//! Line-wise editing keys for the code pane and the node editor (#44): vim's
//! ways into INSERT (`a A I o O`) and VS Code's line copy, cut and paste
//! when nothing is selected.
//!
//! Everything here is a pure function of a text field's text and cursor (byte
//! offsets into that field's own text), so the code pane runs it on the file
//! and the node editor on the text it shows.

/// The line around byte `at`: its start, and its end after the newline (or
/// the end of the text on the last line).
pub fn line_at(text: &str, at: usize) -> (usize, usize) {
    let at = at.min(text.len());
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let end = text[at..].find('\n').map_or(text.len(), |i| at + i + 1);
    (start, end)
}

/// The end of the line's text, before its newline.
fn content_end(text: &str, (start, end): (usize, usize)) -> usize {
    if end > start && text[..end].ends_with('\n') {
        end - 1
    } else {
        end
    }
}

/// The line's leading spaces and tabs.
fn indent(text: &str, start: usize) -> &str {
    let rest = &text[start..];
    let n = rest.len() - rest.trim_start_matches([' ', '\t']).len();
    &rest[..n]
}

/// How a NORMAL key enters INSERT.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Enter {
    /// `a`: after the character under the cursor (not past the line's end).
    After,
    /// `A`: at the end of the line.
    LineEnd,
    /// `I`: at the first non-blank character of the line.
    FirstNonBlank,
    /// `o`: on a new line below, with the current line's indentation.
    Below,
    /// `O`: on a new line above, with the current line's indentation.
    Above,
}

impl Enter {
    pub fn from_char(c: char) -> Option<Enter> {
        Some(match c {
            'a' => Enter::After,
            'A' => Enter::LineEnd,
            'I' => Enter::FirstNonBlank,
            'o' => Enter::Below,
            'O' => Enter::Above,
            _ => return None,
        })
    }
}

/// Where the cursor goes for `how`, and the text when it changes (`o`, `O`).
pub fn enter(text: &str, cursor: usize, how: Enter) -> (Option<String>, usize) {
    let cursor = cursor.min(text.len());
    let line = line_at(text, cursor);
    let end = content_end(text, line);
    match how {
        Enter::After => {
            let next = text[cursor..end].chars().next();
            (None, cursor + next.map_or(0, char::len_utf8))
        }
        Enter::LineEnd => (None, end),
        Enter::FirstNonBlank => (None, line.0 + indent(text, line.0).len()),
        Enter::Below => {
            let ins = format!("\n{}", indent(text, line.0));
            let mut t = text.to_owned();
            t.insert_str(end, &ins);
            (Some(t), end + ins.len())
        }
        Enter::Above => {
            let ind = indent(text, line.0);
            let ins = format!("{ind}\n");
            let mut t = text.to_owned();
            t.insert_str(line.0, &ins);
            (Some(t), line.0 + ind.len())
        }
    }
}

/// A clipboard event in a text field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Clip {
    Copy,
    Cut,
    Paste(String),
}

/// What a line-wise clipboard key did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Applied {
    /// The field's new text (unchanged for a copy).
    pub text: String,
    /// The new cursor, as a byte offset.
    pub cursor: usize,
    /// Text for the clipboard: the whole line, newline included.
    pub copied: Option<String>,
}

/// VS Code's line-wise clipboard, for a field whose selection is
/// `(primary, secondary)` (bytes):
///
/// - Copy or Cut with nothing selected takes the cursor's whole line,
///   newline included (one is added on a last line without one).
/// - Paste of exactly the text of the last whole-line copy (`last`) inserts
///   it above the cursor's line, whatever the column; the cursor stays on
///   its line and column.
///
/// `None` when the event is not line-wise: a selection, or a paste of other
/// text. The field then handles it as usual.
pub fn clip(text: &str, sel: (usize, usize), ev: &Clip, last: Option<&str>) -> Option<Applied> {
    if sel.0 != sel.1 {
        return None;
    }
    let cursor = sel.0.min(text.len());
    let line = line_at(text, cursor);
    let col = text[line.0..cursor].chars().count();
    let mut whole = text[line.0..line.1].to_owned();
    if !whole.ends_with('\n') {
        whole.push('\n');
    }
    match ev {
        Clip::Copy => Some(Applied {
            text: text.to_owned(),
            cursor,
            copied: Some(whole),
        }),
        Clip::Cut => {
            // The last line has no newline of its own: take the one before.
            let (from, to) = if !text[..line.1].ends_with('\n') && line.0 > 0 {
                (line.0 - 1, line.1)
            } else {
                line
            };
            let mut t = text.to_owned();
            t.replace_range(from..to, "");
            let at = from.min(t.len());
            let start = line_at(&t, at).0;
            let end = content_end(&t, line_at(&t, start));
            let cursor = t[start..end]
                .char_indices()
                .nth(col)
                .map_or(end, |(i, _)| start + i);
            Some(Applied {
                text: t,
                cursor,
                copied: Some(whole),
            })
        }
        Clip::Paste(s) => {
            let s = s.replace("\r\n", "\n");
            if last != Some(s.as_str()) || !s.ends_with('\n') {
                return None;
            }
            let mut t = text.to_owned();
            t.insert_str(line.0, &s);
            Some(Applied {
                text: t,
                cursor: cursor + s.len(),
                copied: None,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &str = "let a = 1.0\n    let b = a\nout o = b";

    /// The text with `|` at byte `at`.
    fn show(text: &str, at: usize) -> String {
        format!("{}|{}", &text[..at], &text[at..])
    }

    fn entered(how: Enter, at: usize) -> String {
        let (t, c) = enter(SRC, at, how);
        show(t.as_deref().unwrap_or(SRC), c)
    }

    #[test]
    fn line_bounds() {
        assert_eq!(line_at(SRC, 0), (0, 12));
        assert_eq!(line_at(SRC, 11), (0, 12));
        assert_eq!(line_at(SRC, 12), (12, 26));
        assert_eq!(line_at(SRC, SRC.len()), (26, SRC.len()));
        assert_eq!(line_at("", 0), (0, 0));
    }

    #[test]
    fn a_moves_past_the_character_but_not_the_line() {
        assert_eq!(
            entered(Enter::After, 0),
            "l|et a = 1.0\n    let b = a\nout o = b"
        );
        // At the end of a line `a` stays there.
        assert_eq!(
            entered(Enter::After, 11),
            "let a = 1.0|\n    let b = a\nout o = b"
        );
        assert_eq!(entered(Enter::After, SRC.len()), format!("{SRC}|"));
        // Multi-byte characters move by a whole character.
        let (_, c) = enter("é!", 0, Enter::After);
        assert_eq!(c, 2);
    }

    #[test]
    fn capital_a_and_i_go_to_the_line_ends() {
        assert_eq!(
            entered(Enter::LineEnd, 14),
            "let a = 1.0\n    let b = a|\nout o = b"
        );
        assert_eq!(entered(Enter::LineEnd, 27), format!("{SRC}|"));
        assert_eq!(
            entered(Enter::FirstNonBlank, 24),
            "let a = 1.0\n    |let b = a\nout o = b"
        );
        assert_eq!(entered(Enter::FirstNonBlank, 5), format!("|{SRC}"));
    }

    #[test]
    fn o_opens_a_line_with_the_same_indent() {
        assert_eq!(
            entered(Enter::Below, 14),
            "let a = 1.0\n    let b = a\n    |\nout o = b"
        );
        assert_eq!(
            entered(Enter::Above, 20),
            "let a = 1.0\n    |\n    let b = a\nout o = b"
        );
        // On the last line, without a trailing newline.
        assert_eq!(entered(Enter::Below, 27), format!("{SRC}\n|"));
        assert_eq!(entered(Enter::Above, 0), format!("|\n{SRC}"));
    }

    /// `o` and the text typed after it are one undo step: the app records
    /// the new line as typing, at the cursor the next keystroke starts from.
    #[test]
    fn o_and_the_typing_after_it_undo_together() {
        use std::time::{Duration, Instant};

        use crate::history::{History, Snapshot};

        let mut h = History::default();
        let t0 = Instant::now();
        let snap = |text: &str, cursor| Snapshot {
            text: text.into(),
            cursor,
        };
        let (opened, at) = enter(SRC, 14, Enter::Below);
        let opened = opened.unwrap();
        h.typed(snap(SRC, 14), &opened, at, t0);
        let mut typed = opened.clone();
        typed.insert(at, 'x');
        h.typed(
            snap(&opened, at),
            &typed,
            at + 1,
            t0 + Duration::from_millis(80),
        );
        let r = h.undo(snap(&typed, at + 1)).expect("one step");
        assert_eq!(r.state.text, SRC);
        assert!(!h.can_undo());
    }

    #[test]
    fn vim_letters() {
        let all: Vec<_> = "aAIoO".chars().filter_map(Enter::from_char).collect();
        assert_eq!(all.len(), 5);
        assert_eq!(Enter::from_char('i'), None);
    }

    fn clipped(ev: Clip, sel: (usize, usize), last: Option<&str>) -> Option<(String, String)> {
        clip(SRC, sel, &ev, last).map(|a| (show(&a.text, a.cursor), a.copied.unwrap_or_default()))
    }

    #[test]
    fn copy_without_a_selection_takes_the_line() {
        let (t, copied) = clipped(Clip::Copy, (16, 16), None).unwrap();
        assert_eq!(copied, "    let b = a\n");
        assert_eq!(t, show(SRC, 16));
        // The last line gets a newline, so it pastes as a whole line too.
        let (_, copied) = clipped(Clip::Copy, (30, 30), None).unwrap();
        assert_eq!(copied, "out o = b\n");
        // With a selection the field copies as usual.
        assert_eq!(clipped(Clip::Copy, (16, 18), None), None);
        assert_eq!(clipped(Clip::Cut, (18, 16), None), None);
    }

    #[test]
    fn cut_removes_the_line_and_keeps_the_column() {
        let (t, copied) = clipped(Clip::Cut, (2, 2), None).unwrap();
        assert_eq!(copied, "let a = 1.0\n");
        assert_eq!(t, "  |  let b = a\nout o = b");
        // The last line takes the newline before it.
        let (t, copied) = clipped(Clip::Cut, (28, 28), None).unwrap();
        assert_eq!(copied, "out o = b\n");
        assert_eq!(t, "let a = 1.0\n  |  let b = a");
        // The only line.
        let a = clip("x", (1, 1), &Clip::Cut, None).unwrap();
        assert_eq!((a.text.as_str(), a.cursor), ("", 0));
    }

    #[test]
    fn paste_of_a_copied_line_goes_above() {
        let line = "    let b = a\n";
        // Mid-line: the line goes above, the cursor stays on its text.
        let (t, _) = clipped(Clip::Paste(line.into()), (30, 30), Some(line)).unwrap();
        assert_eq!(t, "let a = 1.0\n    let b = a\n    let b = a\nout |o = b");
        // The clipboard's CRLF (Windows) still matches.
        let crlf = Clip::Paste("    let b = a\r\n".into());
        assert!(clipped(crlf, (0, 0), Some(line)).is_some());
        // Other text, or no line copy, pastes at the cursor as usual.
        assert_eq!(clipped(Clip::Paste("x\n".into()), (0, 0), Some(line)), None);
        assert_eq!(clipped(Clip::Paste(line.into()), (0, 0), None), None);
        // With a selection the paste replaces it as usual.
        assert_eq!(clipped(Clip::Paste(line.into()), (0, 3), Some(line)), None);
    }

    #[test]
    fn copy_then_paste_duplicates_the_line() {
        let copied = clip(SRC, (14, 14), &Clip::Copy, None)
            .unwrap()
            .copied
            .unwrap();
        let a = clip(SRC, (14, 14), &Clip::Paste(copied.clone()), Some(&copied)).unwrap();
        assert_eq!(
            a.text,
            "let a = 1.0\n    let b = a\n    let b = a\nout o = b"
        );
        // Cut then paste puts the line back where it was.
        let cut = clip(SRC, (14, 14), &Clip::Cut, None).unwrap();
        let last = cut.copied.clone().unwrap();
        let back = clip(
            &cut.text,
            (cut.cursor, cut.cursor),
            &Clip::Paste(last.clone()),
            Some(&last),
        )
        .unwrap();
        assert_eq!(back.text, SRC);
    }
}
