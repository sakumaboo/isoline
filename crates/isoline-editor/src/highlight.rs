//! Syntax classes for the code pane, from the real lexer (so highlighting can
//! never disagree with the compiler about what a token is).

use std::ops::Range;

use isoline_lang::lexer::{Tok, lex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Text,
    Keyword,
    Number,
    Color,
    Comment,
    /// A name that is a builtin function.
    Builtin,
    Punct,
    /// Inside a `#[...]` attribute group, from `#[` to its matching `]`
    /// (#94): drawn faded.
    Attr,
    /// An attribute on the cursor's line: drawn readable, like a comment.
    AttrActive,
}

/// The byte ranges of the `#[...]` attribute groups in `src`, each from `#[`
/// to its matching `]` (brackets nested in the arguments included), or to the
/// end of the source when it is unclosed.
pub fn attr_ranges(src: &str) -> Vec<Range<usize>> {
    let lexed = lex(src);
    let mut out = Vec::new();
    let mut open: Option<(usize, u32)> = None;
    for t in &lexed.tokens {
        match (t.tok, open.as_mut()) {
            (Tok::HashBracket, None) => open = Some((t.span.range().start, 1)),
            (Tok::LBracket | Tok::HashBracket, Some((_, depth))) => *depth += 1,
            (Tok::RBracket, Some((start, depth))) => {
                *depth -= 1;
                if *depth == 0 {
                    out.push(*start..t.span.range().end);
                    open = None;
                }
            }
            _ => {}
        }
    }
    if let Some((start, _)) = open {
        out.push(start..src.len());
    }
    out
}

/// Classified byte ranges covering the whole of `src` in order, with every
/// span inside an attribute group as
/// [`Class::Attr`], or as [`Class::AttrActive`] on the line that holds the
/// byte `cursor`. Spans inside a group are cut at line starts, so a group
/// spread over several lines is readable only on the cursor's line.
pub fn classify_at(src: &str, cursor: Option<usize>) -> Vec<(Range<usize>, Class)> {
    let base = classify_plain(src);
    let attrs = attr_ranges(src);
    if attrs.is_empty() {
        return base;
    }
    let line = cursor.map(|c| {
        let mut c = c.min(src.len());
        while !src.is_char_boundary(c) {
            c -= 1;
        }
        let start = src[..c].rfind('\n').map_or(0, |i| i + 1);
        let end = src[c..].find('\n').map_or(src.len(), |i| c + i);
        start..end
    });
    let mut cuts: Vec<usize> = attrs.iter().flat_map(|r| [r.start, r.end]).collect();
    for r in &attrs {
        cuts.extend(
            src[r.clone()]
                .match_indices('\n')
                .map(|(i, _)| r.start + i + 1),
        );
    }
    cuts.sort_unstable();
    cuts.dedup();
    let mut out = Vec::with_capacity(base.len());
    for (r, class) in base {
        let mut at = r.start;
        let ends = cuts
            .iter()
            .copied()
            .filter(|&c| c > r.start && c < r.end)
            .chain([r.end]);
        for end in ends {
            let inside = attrs.iter().any(|a| a.start <= at && at < a.end);
            let class = if !inside {
                class
            } else if line.as_ref().is_some_and(|l| l.start <= at && at <= l.end) {
                Class::AttrActive
            } else {
                Class::Attr
            };
            out.push((at..end, class));
            at = end;
        }
    }
    out
}

/// The lexer's classes, without attributes.
fn classify_plain(src: &str) -> Vec<(Range<usize>, Class)> {
    let lexed = lex(src);
    let mut spans: Vec<(Range<usize>, Class)> = Vec::new();
    for t in &lexed.tokens {
        let class = match t.tok {
            Tok::Eof => continue,
            Tok::Param | Tok::Let | Tok::Out | Tok::Set | Tok::In | Tok::Fn => Class::Keyword,
            Tok::Int | Tok::Float => Class::Number,
            Tok::Color => Class::Color,
            Tok::Ident => {
                let name = &src[t.span.range()];
                if !isoline_lang::builtins::lookup(name).is_empty() {
                    Class::Builtin
                } else {
                    Class::Text
                }
            }
            _ => Class::Punct,
        };
        spans.push((t.span.range(), class));
    }
    for c in &lexed.comments {
        spans.push((c.range(), Class::Comment));
    }
    spans.sort_by_key(|(r, _)| r.start);
    // Fill gaps (whitespace, unlexable bytes) with plain text.
    let mut out = Vec::with_capacity(spans.len() * 2);
    let mut at = 0;
    for (r, c) in spans {
        if r.start < at {
            continue;
        }
        if r.start > at {
            out.push((at..r.start, Class::Text));
        }
        at = r.end;
        out.push((r, c));
    }
    if at < src.len() {
        out.push((at..src.len(), Class::Text));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes() {
        let src = "param k = 2 // two\nout o = fbm(uv) |> invert #fff";
        let spans = classify_at(src, None);
        let class_of = |needle: &str| {
            let at = src.find(needle).unwrap();
            spans.iter().find(|(r, _)| r.start == at).unwrap().1
        };
        assert_eq!(class_of("param"), Class::Keyword);
        assert_eq!(class_of("2"), Class::Number);
        assert_eq!(class_of("// two"), Class::Comment);
        assert_eq!(class_of("fbm"), Class::Builtin);
        assert_eq!(class_of("uv"), Class::Text);
        assert_eq!(class_of("#fff"), Class::Color);
        let f = "fn half(x: float) -> float = x * 0.5";
        assert_eq!(classify_at(f, None)[0], (0..2, Class::Keyword));
        // Spans tile the source exactly.
        let mut at = 0;
        for (r, _) in &spans {
            assert_eq!(r.start, at);
            at = r.end;
        }
        assert_eq!(at, src.len());
    }

    fn texts(src: &str, cursor: Option<usize>, class: Class) -> String {
        classify_at(src, cursor)
            .into_iter()
            .filter(|(_, c)| *c == class)
            .map(|(r, _)| &src[r])
            .collect()
    }

    fn tiles(src: &str, cursor: Option<usize>) {
        let mut at = 0;
        for (r, _) in classify_at(src, cursor) {
            assert_eq!(r.start, at, "{src:?}");
            at = r.end;
        }
        assert_eq!(at, src.len());
    }

    #[test]
    fn attribute_groups_fade() {
        let src = "#[pos(40, -20), doc(\"a [b]\")]\nlet a = f(x).x // c\n#[preview]\nout o = a\n";
        let groups: Vec<&str> = attr_ranges(src).into_iter().map(|r| &src[r]).collect();
        assert_eq!(groups, ["#[pos(40, -20), doc(\"a [b]\")]", "#[preview]"]);
        // With no cursor, every byte of both groups is faded, and nothing else.
        assert_eq!(
            texts(src, None, Class::Attr),
            "#[pos(40, -20), doc(\"a [b]\")]#[preview]"
        );
        assert_eq!(texts(src, None, Class::AttrActive), "");
        // On the cursor's line a group is readable; the others stay faded.
        let at = src.find("preview").unwrap();
        assert_eq!(texts(src, Some(at), Class::AttrActive), "#[preview]");
        assert_eq!(
            texts(src, Some(at), Class::Attr),
            "#[pos(40, -20), doc(\"a [b]\")]"
        );
        // The end of the cursor's line counts as on it.
        let eol = src.find('\n').unwrap();
        assert_eq!(texts(src, Some(eol), Class::Attr), "#[preview]");
        // A cursor on a code line leaves every group faded.
        let at = src.find("let").unwrap();
        assert_eq!(texts(src, Some(at), Class::AttrActive), "");
        // Code keeps its classes.
        assert!(classify_at(src, None).contains(&(at..at + 3, Class::Keyword)));
        assert!(
            classify_at(src, None)
                .iter()
                .any(|(r, c)| &src[r.clone()] == "// c" && *c == Class::Comment)
        );
        tiles(src, None);
        tiles(src, Some(at));
    }

    #[test]
    fn multi_line_and_unclosed_groups() {
        // A group over several lines is cut at its line ends; only the
        // cursor's line is readable.
        let src = "#[pos(1,\n  2)]\nlet a = 1";
        let at = src.find("2)").unwrap();
        assert_eq!(texts(src, Some(at), Class::AttrActive), "  2)]");
        assert_eq!(texts(src, Some(at), Class::Attr), "#[pos(1,\n");
        tiles(src, Some(at));
        // An unclosed group (while typing) fades to the end.
        let src = "let a = 1\n#[pos(1, 2";
        assert_eq!(texts(src, None, Class::Attr), "#[pos(1, 2");
        tiles(src, Some(3));
        // No attributes: the plain classes.
        assert_eq!(
            classify_at("let a = 1", Some(2)),
            classify_plain("let a = 1")
        );
    }
}
