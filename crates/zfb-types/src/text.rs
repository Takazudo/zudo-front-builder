//! Reading authored text files (R10, #5277).
//!
//! Some editors, mostly on Windows, start UTF-8 files with a byte order mark
//! (U+FEFF). Kept in the text it is not whitespace: it glued itself to the
//! first CSS selector, the first `_redirects` rule, or made a JSON file fail
//! with "expected value at line 1 column 1". Every reader of an authored
//! text file goes through here.

use std::io;
use std::path::Path;

/// U+FEFF, the UTF-8 byte order mark.
pub const BOM: char = '\u{feff}';

/// `text` without one leading byte order mark.
pub fn strip_bom(text: &str) -> &str {
    text.strip_prefix(BOM).unwrap_or(text)
}

/// [`std::fs::read_to_string`] without a leading byte order mark.
pub fn read_text(path: impl AsRef<Path>) -> io::Result<String> {
    let mut text = std::fs::read_to_string(path)?;
    if text.starts_with(BOM) {
        text.drain(..BOM.len_utf8());
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_leading_bom_is_removed() {
        assert_eq!(strip_bom("\u{feff}a{}"), "a{}");
        assert_eq!(strip_bom("a\u{feff}"), "a\u{feff}");
        assert_eq!(strip_bom("\u{feff}\u{feff}x"), "\u{feff}x");
        assert_eq!(strip_bom(""), "");
    }

    #[test]
    fn read_text_drops_the_bom() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.css");
        std::fs::write(&path, "\u{feff}.a{color:red}").unwrap();
        assert_eq!(read_text(&path).unwrap(), ".a{color:red}");
        std::fs::write(&path, ".b{}").unwrap();
        assert_eq!(read_text(&path).unwrap(), ".b{}");
    }
}
