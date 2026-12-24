//! Check the MDX `{expressions}` that are emitted as JavaScript, so a
//! mistake is reported at its line in the authored file instead of as a
//! parse error in generated code later (R20 of the 2026-12 plan).

use markdown::mdast::{AttributeContent, AttributeValue, Node};
use markdown::{MdxExpressionKind, MdxSignal};

/// An expression that does not parse, at its 1-based place in the body.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct InvalidExpression {
    pub line: usize,
    pub column: usize,
    pub message: String,
}

/// The first expression in document order that does not parse.
pub(crate) fn first_invalid(node: &Node) -> Option<InvalidExpression> {
    let found = match node {
        Node::MdxTextExpression(e) => locate(&e.value, &MdxExpressionKind::Expression, node),
        Node::MdxFlowExpression(e) => locate(&e.value, &MdxExpressionKind::Expression, node),
        Node::MdxJsxFlowElement(e) => attributes(&e.attributes, node),
        Node::MdxJsxTextElement(e) => attributes(&e.attributes, node),
        _ => None,
    };
    found.or_else(|| node.children()?.iter().find_map(first_invalid))
}

fn attributes(attributes: &[AttributeContent], node: &Node) -> Option<InvalidExpression> {
    attributes.iter().find_map(|attribute| match attribute {
        // The emitter drops an invalid `{...spread}` with its own warning.
        AttributeContent::Expression(_) => None,
        AttributeContent::Property(p) => match &p.value {
            Some(AttributeValue::Expression(e)) => {
                locate(&e.value, &MdxExpressionKind::AttributeValueExpression, node)
            }
            _ => None,
        },
    })
}

fn locate(value: &str, kind: &MdxExpressionKind, node: &Node) -> Option<InvalidExpression> {
    // The emitter turns these `{\letter…}` leaks into string literals (#1779).
    if crate::mdx_jsx_emit::expression_fragment_breaks_downstream_parser(&format!("{{{value}}}")) {
        return None;
    }
    let MdxSignal::Error(message, offset, ..) = check(value, kind) else {
        return None;
    };
    let start = node.position()?;
    let (line, column) = match kind {
        // Attribute spans are not recorded; point at the element.
        MdxExpressionKind::Expression => {
            let before = &value[..offset.min(value.len())];
            match before.rfind('\n') {
                Some(nl) => (
                    start.start.line + before.matches('\n').count(),
                    before[nl + 1..].chars().count() + 1,
                ),
                // `+ 1` steps over the opening `{`.
                None => (
                    start.start.line,
                    start.start.column + 1 + before.chars().count(),
                ),
            }
        }
        _ => (start.start.line, start.start.column),
    };
    Some(InvalidExpression {
        line,
        column,
        message,
    })
}
use swc_core::common::{sync::Lrc, FileName, SourceMap, Spanned};
use swc_core::ecma::parser::{lexer::Lexer, Parser, StringInput, Syntax, TsSyntax};

/// Parse one expression the way markdown-rs's `mdx_expression_parse` hook
/// would; only `Error` matters here.
pub(crate) fn check(value: &str, kind: &MdxExpressionKind) -> MdxSignal {
    // `{}` and `{/* comment */}` are valid and render nothing.
    if is_blank(value) {
        return MdxSignal::Ok;
    }
    let (prefix, suffix) = match kind {
        MdxExpressionKind::AttributeExpression => ("({", "})"),
        _ => ("(", "\n)"),
    };
    let wrapped = format!("{prefix}{value}{suffix}");
    let cm: Lrc<SourceMap> = Default::default();
    let fm = cm.new_source_file(FileName::Anon.into(), wrapped.clone());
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
    let error = match parser.parse_expr() {
        Ok(expr) => match parser.take_errors().into_iter().next() {
            // A private name such as `#custom` only parses inside a class.
            None if !has_private_name(&expr) => return MdxSignal::Ok,
            None => {
                let message = "Could not parse expression: `#name` is only valid inside a class";
                return MdxSignal::Error(
                    message.to_string(),
                    value.find('#').unwrap_or(0),
                    Box::new("zfb".to_string()),
                    Box::new("mdx-expression".to_string()),
                );
            }
            Some(error) => error,
        },
        Err(error) => error,
    };
    let offset = (error.span().lo - fm.start_pos).0 as usize;
    let message = format!("Could not parse expression: {}", error.kind().msg());
    let rule = Box::new("mdx-expression".to_string());
    let source = Box::new("zfb".to_string());
    if format!("{:?}", error.kind()).starts_with("Unterminated") {
        // A `}` inside a string, template or comment closed the expression
        // too early: markdown-rs retries with the text up to the next `}`.
        return MdxSignal::Eof(message, source, rule);
    }
    let offset = offset.saturating_sub(prefix.len()).min(value.len());
    MdxSignal::Error(message, offset, source, rule)
}

fn has_private_name(expr: &swc_core::ecma::ast::Expr) -> bool {
    use swc_core::ecma::visit::{Visit, VisitWith};
    struct Finder(bool);
    impl Visit for Finder {
        fn visit_private_name(&mut self, _: &swc_core::ecma::ast::PrivateName) {
            self.0 = true;
        }
        fn visit_class(&mut self, _: &swc_core::ecma::ast::Class) {}
    }
    let mut finder = Finder(false);
    expr.visit_with(&mut finder);
    finder.0
}

fn is_blank(value: &str) -> bool {
    let mut rest = value.trim();
    loop {
        if rest.is_empty() {
            return true;
        }
        if let Some(after) = rest.strip_prefix("/*") {
            match after.find("*/") {
                Some(end) => rest = after[end + 2..].trim_start(),
                None => return false,
            }
        } else if let Some(after) = rest.strip_prefix("//") {
            match after.find('\n') {
                Some(end) => rest = after[end + 1..].trim_start(),
                None => return true,
            }
        } else {
            return false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compile_error(input: &str) -> Option<InvalidExpression> {
        let options = markdown::ParseOptions::mdx();
        let options = markdown::ParseOptions {
            mdx_esm_parse: Some(Box::new(|_: &str| MdxSignal::Ok)),
            ..options
        };
        first_invalid(&markdown::to_mdast(input, &options).unwrap())
    }

    #[test]
    fn locates_the_first_invalid_expression_in_the_body() {
        let found = compile_error("Intro\n\n## Heading {#custom}\n\nText {1 + 2}\n").unwrap();
        assert_eq!((found.line, found.column), (3, 13));
        assert!(
            found.message.contains("only valid inside a class"),
            "{found:?}"
        );
        let found = compile_error("Some text {a b} more\n").unwrap();
        assert_eq!((found.line, found.column), (1, 14));
        assert!(compile_error("Fine {props.x} and <B c={1} {...d} />\n").is_none());
    }

    fn prose(value: &str) -> MdxSignal {
        check(value, &MdxExpressionKind::Expression)
    }

    #[test]
    fn accepts_valid_and_empty_expressions() {
        for value in [
            "1 + 2",
            "props.title",
            "",
            "  ",
            "/* note */",
            "x => <b>{x}</b>",
        ] {
            assert!(matches!(prose(value), MdxSignal::Ok), "{value:?}");
        }
        assert!(matches!(
            check("...props", &MdxExpressionKind::AttributeExpression),
            MdxSignal::Ok
        ));
    }

    #[test]
    fn reports_offset_inside_the_expression() {
        match prose("#custom") {
            MdxSignal::Error(_, offset, ..) => assert_eq!(offset, 0),
            other => panic!("expected an error, got {other:?}"),
        }
        match prose("a b") {
            MdxSignal::Error(_, offset, ..) => assert_eq!(offset, 2),
            other => panic!("expected an error, got {other:?}"),
        }
    }

    #[test]
    fn unterminated_string_asks_for_more_text() {
        assert!(matches!(prose("\"a"), MdxSignal::Eof(..)));
        assert!(matches!(prose("`a"), MdxSignal::Eof(..)));
    }

    #[test]
    fn incomplete_expression_is_an_error_at_its_end() {
        match prose("1 +") {
            MdxSignal::Error(_, offset, ..) => assert_eq!(offset, 3),
            other => panic!("expected an error, got {other:?}"),
        }
    }
}
