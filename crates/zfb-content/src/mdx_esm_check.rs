//! Tell real MDX `import`/`export` statements from prose that merely starts
//! with the word (R7 of the 2026-12 plan). markdown-rs hands every block
//! that starts with `import ` or `export ` to the ESM hook, and the emitter
//! drops ESM blocks, so a paragraph such as `export your data as CSV.`
//! vanished without a word.

use markdown::mdast::Node;
use markdown::unist::Position;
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

/// Parse `value` again as plain text blocks (no ESM) and move the result to
/// where `value` sits in the document, so it can replace the ESM node.
pub(crate) fn reparse_as_text(
    value: &str,
    position: Option<&Position>,
    options: &markdown::ParseOptions,
) -> Option<Vec<Node>> {
    let options = markdown::ParseOptions {
        constructs: options.constructs.clone(),
        gfm_strikethrough_single_tilde: options.gfm_strikethrough_single_tilde,
        math_text_single_dollar: options.math_text_single_dollar,
        mdx_esm_parse: None,
        mdx_expression_parse: None,
    };
    let Ok(Node::Root(root)) = zfb_md_ast::to_mdast_guarded(value, &options) else {
        return None;
    };
    let mut children = root.children;
    if let Some(start) = position.map(|p| p.start.clone()) {
        for child in &mut children {
            shift(child, &start);
        }
    }
    Some(children)
}

fn shift(node: &mut Node, start: &markdown::unist::Point) {
    if let Some(position) = node.position_mut() {
        for point in [&mut position.start, &mut position.end] {
            if point.line == 1 {
                point.column += start.column - 1;
            }
            point.line += start.line - 1;
            point.offset += start.offset;
        }
    }
    if let Some(children) = node.children_mut() {
        for child in children {
            shift(child, start);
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
