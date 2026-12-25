//! Tell real MDX `import`/`export` statements from prose that merely starts
//! with the word (R7 of the 2026-12 plan). markdown-rs hands every block
//! that starts with `import ` or `export ` to the ESM hook, and the emitter
//! drops ESM blocks, so a paragraph such as `export your data as CSV.`
//! vanished without a word.

use markdown::mdast::Node;
use markdown::unist::Position;
use markdown::MdxSignal;
use swc_core::common::{sync::Lrc, FileName, SourceMap, Spanned};
use swc_core::ecma::parser::{lexer::Lexer, Parser, StringInput, Syntax, TsSyntax};

/// An ESM block that does not parse as a module, at its 1-based place in
/// the body.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct InvalidEsm {
    pub line: usize,
    pub column: usize,
    pub message: String,
}

/// Parse `value` as a TypeScript/JSX module; on failure return the byte
/// offset into `value` and the parser's message.
fn parse_error(value: &str) -> Option<(usize, String)> {
    let cm: Lrc<SourceMap> = Default::default();
    let fm = cm.new_source_file(FileName::Anon.into(), value.to_string());
    let lexer = Lexer::new(
        Syntax::Typescript(TsSyntax {
            tsx: true,
            ..Default::default()
        }),
        Default::default(),
        StringInput::from(&*fm),
        None,
    );
    let mut parser = Parser::new_from(lexer);
    let error = match parser.parse_module() {
        Ok(_) => parser.take_errors().into_iter().next()?,
        Err(error) => error,
    };
    let offset = ((error.span().lo - fm.start_pos).0 as usize).min(value.len());
    Some((offset, error.kind().msg().to_string()))
}

/// Check one top-level `MdxjsEsm` node.
pub(crate) fn check(value: &str, position: Option<&Position>) -> Option<InvalidEsm> {
    let (offset, reason) = parse_error(value)?;
    let start = position.map_or((1, 1), |p| (p.start.line, p.start.column));
    let mut offset = offset;
    while !value.is_char_boundary(offset) {
        offset -= 1;
    }
    let before = &value[..offset];
    let (line, column) = match before.rfind('\n') {
        Some(nl) => (
            start.0 + before.matches('\n').count(),
            before[nl + 1..].chars().count() + 1,
        ),
        None => (start.0, start.1 + before.chars().count()),
    };
    let keyword = if value.starts_with("import") {
        "import"
    } else {
        "export"
    };
    Some(InvalidEsm {
        line,
        column,
        message: format!(
            "This block starts with `{keyword}` but is not a valid JavaScript `{keyword}` statement: {reason}"
        ),
    })
}

/// The `mdx_esm_parse` hook for a document whose body is `input`. A block
/// that stops in the middle of a statement asks markdown-rs for more lines,
/// so a real statement with a blank line inside (`export const meta = {` …
/// blank line … `}`) stays one block. The last block of the document has no
/// more lines to ask for, and markdown-rs would fail the whole parse, so it
/// is accepted like everything else and judged by [`check`] once the whole
/// document is parsed.
pub(crate) fn hook(value: &str, input: &str) -> MdxSignal {
    match parse_error(value) {
        Some((offset, reason))
            if offset >= value.trim_end().len()
                && !input.trim_end().ends_with(value.trim_end()) =>
        {
            MdxSignal::Eof(
                reason,
                Box::new("zfb".to_string()),
                Box::new("mdx-esm".to_string()),
            )
        }
        _ => MdxSignal::Ok,
    }
}

/// Byte offsets of the top-level `MdxjsEsm` blocks that are not modules,
/// with the first failure.
pub(crate) fn invalid_blocks(root: &Node) -> (Vec<usize>, Option<InvalidEsm>) {
    let mut offsets = Vec::new();
    let mut first = None;
    for child in root.children().into_iter().flatten() {
        let Node::MdxjsEsm(esm) = child else { continue };
        let Some(found) = check(&esm.value, esm.position.as_ref()) else {
            continue;
        };
        if let Some(position) = &esm.position {
            offsets.push(position.start.offset);
        }
        first.get_or_insert(found);
    }
    (offsets, first)
}

/// Upper-case the first letter of each block at `offsets` so markdown-rs
/// reads it as text. The byte length does not change, so every position in
/// the new parse still points into the original source.
pub(crate) fn hide_keywords(input: &str, offsets: &[usize]) -> String {
    let mut bytes = input.as_bytes().to_vec();
    for &offset in offsets {
        if let Some(byte) = bytes.get_mut(offset) {
            byte.make_ascii_uppercase();
        }
    }
    String::from_utf8(bytes).expect("only an ASCII letter changed")
}

/// Undo [`hide_keywords`] in the text nodes that start at `offsets`.
pub(crate) fn restore_keywords(node: &mut Node, offsets: &[usize]) {
    if let Node::Text(text) = node {
        let starts_at_offset = text
            .position
            .as_ref()
            .is_some_and(|p| offsets.contains(&p.start.offset));
        if starts_at_offset {
            if let Some(first) = text.value.get_mut(..1) {
                first.make_ascii_lowercase();
            }
        }
    }
    if let Some(children) = node.children_mut() {
        for child in children {
            restore_keywords(child, offsets);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_real_statements() {
        for value in [
            "import { Foo } from \"pkg\"",
            "import Foo from './foo.tsx'\nimport type { Bar } from 'bar'",
            "export const meta = { title: \"x\" }",
            "export const Box = () => <div className=\"b\">hi</div>",
            "export default function Layout({ children }) {\n  return <main>{children}</main>\n}",
            "export { a as b } from \"./a\"",
            "export * from \"./all\"",
        ] {
            assert_eq!(check(value, None), None, "{value}");
        }
    }

    #[test]
    fn rejects_prose() {
        for value in [
            "export your data as CSV and send it.",
            "export your data as CSV and send it.\n- item one\n- item two",
            "import duties are paid at the border.",
            "export NODE_ENV=production",
            "import 文は使いません。",
        ] {
            let found = check(value, None).unwrap_or_else(|| panic!("{value}"));
            assert_eq!(found.line, 1, "{value}: {found:?}");
            assert!(
                found.message.starts_with("This block starts with"),
                "{found:?}"
            );
        }
    }
}
