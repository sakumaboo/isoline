//! Byte offsets of the source and LSP positions (line, UTF-16 column).

use lsp_types::{Position, Range};

/// The line starts of a text, to map between byte offsets and positions.
pub struct Lines<'a> {
    text: &'a str,
    starts: Vec<usize>,
}

impl<'a> Lines<'a> {
    pub fn new(text: &'a str) -> Lines<'a> {
        let mut starts = vec![0];
        starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
        Lines { text, starts }
    }

    /// The position of byte `offset` (clamped to the text, and back to a
    /// character boundary).
    pub fn position(&self, offset: usize) -> Position {
        let mut offset = offset.min(self.text.len());
        while !self.text.is_char_boundary(offset) {
            offset -= 1;
        }
        let line = match self.starts.binary_search(&offset) {
            Ok(i) => i,
            Err(i) => i - 1,
        };
        let col: usize = self.text[self.starts[line]..offset]
            .chars()
            .map(char::len_utf16)
            .sum();
        Position::new(line as u32, col as u32)
    }

    /// The byte offset of `pos`; a column past the end of its line is the
    /// line's end, a line past the end the text's end.
    pub fn offset(&self, pos: Position) -> usize {
        let Some(&start) = self.starts.get(pos.line as usize) else {
            return self.text.len();
        };
        let end = self
            .starts
            .get(pos.line as usize + 1)
            .map_or(self.text.len(), |&e| e - 1);
        let line = &self.text[start..end];
        let line = line.strip_suffix('\r').unwrap_or(line);
        let mut col = 0;
        for (i, c) in line.char_indices() {
            if col >= pos.character as usize {
                return start + i;
            }
            col += c.len_utf16();
        }
        start + line.len()
    }

    pub fn range(&self, bytes: std::ops::Range<usize>) -> Range {
        Range::new(self.position(bytes.start), self.position(bytes.end))
    }

    pub fn span(&self, span: isoline_lang::Span) -> Range {
        self.range(span.range())
    }

    pub fn bytes(&self, range: Range) -> std::ops::Range<usize> {
        let a = self.offset(range.start);
        a..self.offset(range.end).max(a)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_count_utf16_units() {
        let t = "// é😀\nlet a = 1\r\nout o = a";
        let l = Lines::new(t);
        // `é` is one unit, `😀` two.
        assert_eq!(l.position(t.find('\n').unwrap()), Position::new(0, 6));
        assert_eq!(l.offset(Position::new(0, 4)), t.find('😀').unwrap());
        assert_eq!(l.offset(Position::new(1, 4)), t.find("a =").unwrap());
        // Past the end of a CRLF line: before the `\r`.
        assert_eq!(l.offset(Position::new(1, 99)), t.find('\r').unwrap());
        assert_eq!(l.position(t.len()), Position::new(2, 9));
        assert_eq!(l.offset(Position::new(9, 0)), t.len());
    }
}
