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
}

/// Classified byte ranges covering the whole of `src` in order.
pub fn classify(src: &str) -> Vec<(Range<usize>, Class)> {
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
        let spans = classify(src);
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
        assert_eq!(classify(f)[0], (0..2, Class::Keyword));
        // Spans tile the source exactly.
        let mut at = 0;
        for (r, _) in &spans {
            assert_eq!(r.start, at);
            at = r.end;
        }
        assert_eq!(at, src.len());
    }
}
