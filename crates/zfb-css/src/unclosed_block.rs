//! Find a `{` that the stylesheet never closes.
//!
//! The CSS syntax spec closes every open block at the end of the input, so
//! Lightning CSS accepts `.a { color: red;` without a word (#5301). The
//! missing `}` usually swallows every rule after it, so zfb reports it.

use std::path::Path;

use crate::css_imports::CssSourceError;

/// The 1-based line and column of the innermost `{` still open at the end of
/// `css`, skipping comments, strings, escapes and unquoted `url(...)`.
pub fn find_unclosed_block(css: &str) -> Option<(usize, usize)> {
    let bytes = css.as_bytes();
    let mut open: Vec<usize> = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                index = match css[index + 2..].find("*/") {
                    Some(end) => index + 2 + end + 2,
                    None => bytes.len(),
                };
                continue;
            }
            b'"' | b'\'' => {
                index = skip_string(bytes, index);
                continue;
            }
            b'\\' => {
                index += 2;
                continue;
            }
            b'(' if is_unquoted_url(bytes, index) => {
                index = bytes[index..]
                    .iter()
                    .position(|byte| *byte == b')')
                    .map_or(bytes.len(), |end| index + end + 1);
                continue;
            }
            b'{' => open.push(index),
            b'}' => {
                open.pop();
            }
            _ => {}
        }
        index += 1;
    }
    open.last().map(|&offset| line_and_column(css, offset))
}

/// An error at the unclosed `{` in `css`, read from `file`. A file of an
/// installed package (its real path is under `node_modules`, the pnpm store
/// included) is left to close silently as before: its user cannot edit it.
/// A workspace package linked into `node_modules` resolves to its own folder
/// and is still checked.
pub fn check_unclosed_block(file: &Path, css: &str) -> Result<(), CssSourceError> {
    if is_installed_package_file(file) {
        return Ok(());
    }
    match find_unclosed_block(css) {
        Some((line, column)) => Err(CssSourceError {
            file: file.to_path_buf(),
            line,
            column,
            message: "this `{` is never closed; add the missing `}`".to_string(),
        }),
        None => Ok(()),
    }
}

fn is_installed_package_file(file: &Path) -> bool {
    let real = std::fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
    real.components()
        .any(|part| part.as_os_str() == "node_modules")
}

/// Skip a quoted string starting at `start`. A string also ends at an
/// unescaped newline, as the CSS tokenizer ends a bad string there.
fn skip_string(bytes: &[u8], start: usize) -> usize {
    let quote = bytes[start];
    let mut index = start + 1;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index += 2,
            b'\n' | b'\r' => return index,
            byte if byte == quote => return index + 1,
            _ => index += 1,
        }
    }
    bytes.len()
}

/// Whether the `(` at `paren` opens a `url(` whose argument is unquoted, which
/// CSS reads as one token up to the next `)`.
fn is_unquoted_url(bytes: &[u8], paren: usize) -> bool {
    if paren < 3 || !bytes[paren - 3..paren].eq_ignore_ascii_case(b"url") {
        return false;
    }
    if paren > 3 {
        let before = bytes[paren - 4];
        if before.is_ascii_alphanumeric() || matches!(before, b'-' | b'_' | b'\\') || before >= 0x80
        {
            return false;
        }
    }
    let argument = bytes[paren + 1..]
        .iter()
        .find(|byte| !byte.is_ascii_whitespace());
    !matches!(argument, Some(b'"' | b'\''))
}

fn line_and_column(css: &str, offset: usize) -> (usize, usize) {
    let before = &css[..offset];
    let line = before.matches('\n').count() + 1;
    let line_start = before.rfind('\n').map_or(0, |newline| newline + 1);
    let column = before[line_start..].chars().count() + 1;
    (line, column)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_the_open_brace_at_end_of_file() {
        assert_eq!(find_unclosed_block(".a { color: red;"), Some((1, 4)));
        assert_eq!(
            find_unclosed_block(".ok { color: blue; }\n\n.a {\n  color: red;\n"),
            Some((3, 4))
        );
    }

    #[test]
    fn reports_the_innermost_open_brace() {
        let css = "@media (width > 1px) {\n  .a {\n    color: red;\n";
        assert_eq!(find_unclosed_block(css), Some((2, 6)));
        let css = "@media (width > 1px) {\n  .a { color: red; }\n";
        assert_eq!(find_unclosed_block(css), Some((1, 22)));
    }

    #[test]
    fn closed_stylesheets_pass() {
        for css in [
            "",
            ".a { color: red; }",
            ".a { & .b { color: red; } }",
            "@layer x { .a { --v: { a: b }; } }",
            "/* { */ .a { color: red; }",
            ".a::before { content: \"{\"; }",
            ".a::before { content: '\\'{'; }",
            ".a\\{ { color: red; }",
            ".a { background: url(data:image/svg+xml,{x}); }",
            ".a { background: URL( a{.png ); }",
            ".a { background: url(\"{\"); }",
        ] {
            assert_eq!(find_unclosed_block(css), None, "{css}");
        }
    }

    #[test]
    fn braces_in_ignored_text_do_not_close_a_block() {
        assert_eq!(find_unclosed_block(".a { /* } */"), Some((1, 4)));
        assert_eq!(find_unclosed_block(".a { content: \"}\";"), Some((1, 4)));
        assert_eq!(find_unclosed_block(".a { b: \\}"), Some((1, 4)));
        // A function named like url( but longer is an ordinary parenthesis.
        assert_eq!(find_unclosed_block(".a { b: myurl(}"), None);
    }

    #[test]
    fn a_newline_ends_a_bad_string() {
        assert_eq!(find_unclosed_block(".a { content: \"x\n}"), None);
    }

    #[test]
    fn an_unclosed_comment_hides_the_rest() {
        assert_eq!(find_unclosed_block(".a { color: red; } /* .b {"), None);
    }

    #[test]
    fn columns_count_characters() {
        assert_eq!(find_unclosed_block("/* é */ .a {"), Some((1, 12)));
    }

    #[test]
    fn check_names_the_file_and_position() {
        let error = check_unclosed_block(Path::new("styles/a.css"), "\n.a { color: red;")
            .expect_err("unclosed block");
        assert_eq!((error.line, error.column), (2, 4));
        assert_eq!(
            error.to_string(),
            "styles/a.css:2:4: this `{` is never closed; add the missing `}`"
        );
    }
}
