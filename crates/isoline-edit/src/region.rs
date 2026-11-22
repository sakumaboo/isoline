//! The part of the file a node editor shows (#15, #49): a byte range plus
//! the indentation it hides.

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

#[cfg(test)]
mod tests {
    use super::*;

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
