//! Lexer for `.isoline` source.

use crate::diag::{Diagnostic, Span};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tok {
    Ident,
    Int,
    Float,
    Color,
    // keywords
    Param,
    Let,
    Out,
    Set,
    In,
    // punctuation
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Pipe,
    Dot,
    DotDot,
    Comma,
    Colon,
    Eq,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Eof,
}

impl Tok {
    pub fn describe(self) -> &'static str {
        match self {
            Tok::Ident => "identifier",
            Tok::Int | Tok::Float => "number",
            Tok::Color => "colour literal",
            Tok::Param => "`param`",
            Tok::Let => "`let`",
            Tok::Out => "`out`",
            Tok::Set => "`set`",
            Tok::In => "`in`",
            Tok::Plus => "`+`",
            Tok::Minus => "`-`",
            Tok::Star => "`*`",
            Tok::Slash => "`/`",
            Tok::Percent => "`%`",
            Tok::Pipe => "`|>`",
            Tok::Dot => "`.`",
            Tok::DotDot => "`..`",
            Tok::Comma => "`,`",
            Tok::Colon => "`:`",
            Tok::Eq => "`=`",
            Tok::LParen => "`(`",
            Tok::RParen => "`)`",
            Tok::LBracket => "`[`",
            Tok::RBracket => "`]`",
            Tok::Eof => "end of file",
        }
    }

    pub fn is_stmt_keyword(self) -> bool {
        matches!(self, Tok::Param | Tok::Let | Tok::Out | Tok::Set)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    pub tok: Tok,
    pub span: Span,
}

/// Output of [`lex`]: tokens (always ending with `Eof`), comment spans, errors.
pub struct Lexed {
    pub tokens: Vec<Token>,
    pub comments: Vec<Span>,
    pub diagnostics: Vec<Diagnostic>,
}

pub fn lex(src: &str) -> Lexed {
    let b = src.as_bytes();
    let mut i = 0;
    let mut tokens = Vec::new();
    let mut comments = Vec::new();
    let mut diagnostics = Vec::new();
    while i < b.len() {
        let c = b[i];
        let start = i;
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            let end = if i > start && b[i - 1] == b'\r' {
                i - 1
            } else {
                i
            };
            comments.push(Span::new(start, end));
            continue;
        }
        let digit_at = |k: usize| b.get(k).is_some_and(|c| c.is_ascii_digit());
        let tok = if c.is_ascii_alphabetic() || c == b'_' {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            match &src[start..i] {
                "param" => Tok::Param,
                "let" => Tok::Let,
                "out" => Tok::Out,
                "set" => Tok::Set,
                "in" => Tok::In,
                _ => Tok::Ident,
            }
        } else if c.is_ascii_digit() || (c == b'.' && digit_at(i + 1)) {
            let mut is_float = false;
            while digit_at(i) {
                i += 1;
            }
            if i < b.len() && b[i] == b'.' && digit_at(i + 1) {
                is_float = true;
                i += 1;
                while digit_at(i) {
                    i += 1;
                }
            }
            if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
                let mut k = i + 1;
                if k < b.len() && (b[k] == b'+' || b[k] == b'-') {
                    k += 1;
                }
                if digit_at(k) {
                    is_float = true;
                    i = k;
                    while digit_at(i) {
                        i += 1;
                    }
                }
            }
            if is_float { Tok::Float } else { Tok::Int }
        } else if c == b'#' {
            i += 1;
            while i < b.len() && b[i].is_ascii_alphanumeric() {
                i += 1;
            }
            let hex = &src[start + 1..i];
            if !matches!(hex.len(), 3 | 4 | 6 | 8) || !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
                diagnostics.push(
                    Diagnostic::error(
                        "E0003",
                        format!("invalid colour literal `{}`", &src[start..i]),
                    )
                    .at(
                        Span::new(start, i),
                        "expected #rgb, #rgba, #rrggbb or #rrggbbaa",
                    ),
                );
            }
            Tok::Color
        } else {
            let two = b.get(i + 1).copied();
            let (t, n) = match (c, two) {
                (b'|', Some(b'>')) => (Some(Tok::Pipe), 2),
                (b'.', Some(b'.')) => (Some(Tok::DotDot), 2),
                (b'+', _) => (Some(Tok::Plus), 1),
                (b'-', _) => (Some(Tok::Minus), 1),
                (b'*', _) => (Some(Tok::Star), 1),
                (b'/', _) => (Some(Tok::Slash), 1),
                (b'%', _) => (Some(Tok::Percent), 1),
                (b'.', _) => (Some(Tok::Dot), 1),
                (b',', _) => (Some(Tok::Comma), 1),
                (b':', _) => (Some(Tok::Colon), 1),
                (b'=', _) => (Some(Tok::Eq), 1),
                (b'(', _) => (Some(Tok::LParen), 1),
                (b')', _) => (Some(Tok::RParen), 1),
                (b'[', _) => (Some(Tok::LBracket), 1),
                (b']', _) => (Some(Tok::RBracket), 1),
                _ => (None, 1),
            };
            match t {
                Some(t) => {
                    i += n;
                    t
                }
                None => {
                    // Skip the whole (possibly multi-byte) character.
                    let ch = src[start..].chars().next().unwrap();
                    i += ch.len_utf8();
                    let mut d = Diagnostic::error("E0001", format!("unexpected character `{ch}`"))
                        .at(Span::new(start, i), "not valid here");
                    if ch == '|' {
                        d = d.note("the pipe operator is `|>`");
                    }
                    diagnostics.push(d);
                    continue;
                }
            }
        };
        tokens.push(Token {
            tok,
            span: Span::new(start, i),
        });
    }
    tokens.push(Token {
        tok: Tok::Eof,
        span: Span::new(b.len(), b.len()),
    });
    Lexed {
        tokens,
        comments,
        diagnostics,
    }
}

/// Parse a colour literal (`#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`) into sRGB 0..1 components.
pub fn parse_color(text: &str) -> Option<[f32; 4]> {
    let hex = text.strip_prefix('#')?;
    let digit = |c: u8| (c as char).to_digit(16).map(|d| d as f32);
    let bytes = hex.as_bytes();
    let mut out = [0.0, 0.0, 0.0, 1.0];
    match bytes.len() {
        3 | 4 => {
            for (k, &c) in bytes.iter().enumerate() {
                out[k] = digit(c)? * 17.0 / 255.0;
            }
        }
        6 | 8 => {
            for k in 0..bytes.len() / 2 {
                out[k] = (digit(bytes[2 * k])? * 16.0 + digit(bytes[2 * k + 1])?) / 255.0;
            }
        }
        _ => return None,
    }
    Some(out)
}

/// sRGB transfer function → linear.
pub fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        libm::powf((c + 0.055) / 1.055, 2.4)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(src: &str) -> Vec<Tok> {
        lex(src).tokens.iter().map(|t| t.tok).collect()
    }

    #[test]
    fn numbers_and_ranges() {
        use Tok::*;
        assert_eq!(kinds("0.0..0.1"), vec![Float, DotDot, Float, Eof]);
        assert_eq!(kinds("1..32"), vec![Int, DotDot, Int, Eof]);
        assert_eq!(kinds(".5 1e-3 12"), vec![Float, Float, Int, Eof]);
        assert_eq!(kinds("uv.xy"), vec![Ident, Dot, Ident, Eof]);
    }

    #[test]
    fn keywords_comments_colors() {
        use Tok::*;
        let l = lex("param x = #ffcd75 // hi\nout y = x |> f");
        assert_eq!(l.comments.len(), 1);
        assert!(l.diagnostics.is_empty());
        let k: Vec<Tok> = l.tokens.iter().map(|t| t.tok).collect();
        assert_eq!(
            k,
            vec![
                Param, Ident, Eq, Color, Out, Ident, Eq, Ident, Pipe, Ident, Eof
            ]
        );
    }

    #[test]
    fn bad_chars() {
        let l = lex("let a = 1 $ 2 #ggg");
        assert_eq!(l.diagnostics.len(), 2);
    }

    #[test]
    fn colors() {
        assert_eq!(parse_color("#fff"), Some([1.0, 1.0, 1.0, 1.0]));
        assert_eq!(parse_color("#00000080").unwrap()[3], 128.0 / 255.0);
    }
}
