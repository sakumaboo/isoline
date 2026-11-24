//! Lexer for `.isoline` source.

use crate::diag::{Diagnostic, Span};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tok {
    Ident,
    Int,
    Float,
    Color,
    /// `"..."`; valid only as an attribute argument (the parser enforces this).
    Str,
    // keywords
    Param,
    Let,
    Out,
    Set,
    Block,
    /// `fn` (docs/reference/language.md).
    Fn,
    /// `pass` (docs/design/passes.md).
    Pass,
    In,
    /// `with`, before a `pass` item's settings.
    With,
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
    LBrace,
    RBrace,
    /// `->`, between a block's inputs and its outputs.
    Arrow,
    /// `#[`, opening an attribute group.
    HashBracket,
    Eof,
}

impl Tok {
    pub fn describe(self) -> &'static str {
        match self {
            Tok::Ident => "identifier",
            Tok::Int | Tok::Float => "number",
            Tok::Color => "colour literal",
            Tok::Str => "string literal",
            Tok::Param => "`param`",
            Tok::Let => "`let`",
            Tok::Out => "`out`",
            Tok::Set => "`set`",
            Tok::Block => "`block`",
            Tok::Fn => "`fn`",
            Tok::Pass => "`pass`",
            Tok::In => "`in`",
            Tok::With => "`with`",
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
            Tok::LBrace => "`{`",
            Tok::RBrace => "`}`",
            Tok::Arrow => "`->`",
            Tok::HashBracket => "`#[`",
            Tok::Eof => "end of file",
        }
    }

    pub fn is_stmt_keyword(self) -> bool {
        matches!(
            self,
            Tok::Param | Tok::Let | Tok::Out | Tok::Set | Tok::Block | Tok::Fn | Tok::Pass
        )
    }

    /// Can this token begin a top-level item (a statement or its attributes)?
    /// Statements end, and error recovery resyncs, at these tokens.
    pub fn starts_item(self) -> bool {
        self.is_stmt_keyword() || self == Tok::HashBracket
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
                "block" => Tok::Block,
                "fn" => Tok::Fn,
                "pass" => Tok::Pass,
                "in" => Tok::In,
                "with" => Tok::With,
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
        } else if c == b'#' && b.get(i + 1) == Some(&b'[') {
            i += 2;
            Tok::HashBracket
        } else if c == b'"' {
            i += 1;
            loop {
                match b.get(i) {
                    None | Some(b'\n') | Some(b'\r') => {
                        diagnostics.push(
                            Diagnostic::error("E0004", "unterminated string literal")
                                .at(Span::new(start, i), "the string starts here")
                                .note("a string must end with `\"` on the same line"),
                        );
                        break;
                    }
                    Some(b'"') => {
                        i += 1;
                        break;
                    }
                    Some(b'\\') => match src[i + 1..].chars().next() {
                        Some('"' | '\\') => i += 2,
                        next => {
                            // `\` at the end of a line: only flag the backslash.
                            let len = 1 + next
                                .filter(|&ch| ch != '\n' && ch != '\r')
                                .map_or(0, char::len_utf8);
                            diagnostics.push(
                                Diagnostic::error(
                                    "E0005",
                                    format!("invalid escape `{}` in string", &src[i..i + len]),
                                )
                                .at(Span::new(i, i + len), "not a valid escape")
                                .note(r#"the only escapes are `\"` and `\\`"#),
                            );
                            i += len;
                        }
                    },
                    Some(_) => i += src[i..].chars().next().unwrap().len_utf8(),
                }
            }
            Tok::Str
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
                (b'-', Some(b'>')) => (Some(Tok::Arrow), 2),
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
                (b'{', _) => (Some(Tok::LBrace), 1),
                (b'}', _) => (Some(Tok::RBrace), 1),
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
    fn attribute_opener_vs_colours() {
        use Tok::*;
        let l = lex("#[color(#ffb000), pos(-4, 8)] #fff #[x]");
        assert!(l.diagnostics.is_empty(), "{:?}", l.diagnostics);
        let k: Vec<Tok> = l.tokens.iter().map(|t| t.tok).collect();
        assert_eq!(
            k,
            vec![
                HashBracket,
                Ident,
                LParen,
                Color,
                RParen,
                Comma,
                Ident,
                LParen,
                Minus,
                Int,
                Comma,
                Int,
                RParen,
                RBracket,
                Color,
                HashBracket,
                Ident,
                RBracket,
                Eof
            ]
        );
        assert_eq!(l.tokens[0].span.len(), 2);
        // `# [` (with a space) is not an opener: it is a bad colour then a `[`.
        let l = lex("# [");
        assert_eq!(l.diagnostics[0].code, "E0003");
        assert_eq!(l.tokens[1].tok, LBracket);
    }

    #[test]
    fn strings_with_escapes() {
        let src = r#""plain" "say \"hi\"" "back\\slash" "ünï""#;
        let l = lex(src);
        assert!(l.diagnostics.is_empty(), "{:?}", l.diagnostics);
        let texts: Vec<&str> = l.tokens[..4]
            .iter()
            .inspect(|t| assert_eq!(t.tok, Tok::Str))
            .map(|t| &src[t.span.range()])
            .collect();
        assert_eq!(
            texts,
            [
                r#""plain""#,
                r#""say \"hi\"""#,
                r#""back\\slash""#,
                r#""ünï""#
            ]
        );

        let l = lex(r#""bad \n escape""#);
        assert_eq!(l.diagnostics.len(), 1);
        assert_eq!(l.diagnostics[0].code, "E0005");
        assert_eq!(l.tokens[0].tok, Tok::Str);
        assert_eq!(l.tokens[1].tok, Tok::Eof);
    }

    #[test]
    fn unterminated_string() {
        use Tok::*;
        let src = "#[doc(\"no end)]\nlet a = 1";
        let l = lex(src);
        assert_eq!(l.diagnostics.len(), 1);
        assert_eq!(l.diagnostics[0].code, "E0004");
        let k: Vec<Tok> = l.tokens.iter().map(|t| t.tok).collect();
        // The string stops at the end of the line, so the next line lexes normally.
        assert_eq!(
            k,
            vec![HashBracket, Ident, LParen, Str, Let, Ident, Eq, Int, Eof]
        );
        assert_eq!(&src[l.tokens[3].span.range()], "\"no end)]");
        assert_eq!(lex("\"").diagnostics[0].code, "E0004");
    }

    #[test]
    fn block_tokens() {
        use Tok::*;
        let l = lex("block m(d = s) -> (a: float, b) { a->b - >c }");
        assert!(l.diagnostics.len() == 1, "{:?}", l.diagnostics); // the lone `>`
        let k: Vec<Tok> = l.tokens.iter().map(|t| t.tok).collect();
        assert_eq!(
            k,
            vec![
                Block, Ident, LParen, Ident, Eq, Ident, RParen, Arrow, LParen, Ident, Colon, Ident,
                Comma, Ident, RParen, LBrace, Ident, Arrow, Ident, Minus, Ident, RBrace, Eof
            ]
        );
        assert_eq!(l.tokens[7].span.len(), 2);
        assert!(Block.is_stmt_keyword() && Block.starts_item());
        // `blocks` and `block_1` are ordinary names.
        assert_eq!(kinds("blocks block_1"), vec![Ident, Ident, Eof]);
    }

    #[test]
    fn fn_keyword() {
        use Tok::*;
        assert_eq!(kinds("fn fns fn_1"), vec![Fn, Ident, Ident, Eof]);
        assert!(Fn.is_stmt_keyword() && Fn.starts_item());
        assert_eq!(Fn.describe(), "`fn`");
    }

    #[test]
    fn pass_keywords() {
        use Tok::*;
        assert_eq!(
            kinds("pass p = h with res=512"),
            vec![Pass, Ident, Eq, Ident, With, Ident, Eq, Int, Eof]
        );
        assert_eq!(kinds("passes with_ pass_1"), vec![Ident, Ident, Ident, Eof]);
        assert!(Pass.is_stmt_keyword() && Pass.starts_item());
        // `with` only ends a pass item's value; it never starts an item.
        assert!(!With.is_stmt_keyword() && !With.starts_item());
    }

    #[test]
    fn colors() {
        assert_eq!(parse_color("#fff"), Some([1.0, 1.0, 1.0, 1.0]));
        assert_eq!(parse_color("#00000080").unwrap()[3], 128.0 / 255.0);
    }
}
