//! When a single `$` opens inline math (R9 of the 2026-12 plan, #5195).
//!
//! markdown-rs pairs any two `$`, so `It costs $5 or $10.` became math. The
//! rule, used by every parse that turns `math_text` on:
//!
//! - the opening `$` is not followed by whitespace,
//! - the closing `$` is not preceded by whitespace and not followed by a
//!   digit.
//!
//! A pair that breaks it is not math: its opening `$` is text, and the
//! closing `$` may open or close another pair (`$5 and $x$` keeps `x` as
//! math). `\$` is always a literal dollar, and `$$` runs are not affected.
//!
//! markdown-rs has no hook for this, so the opening `$` of each broken pair
//! is replaced with a placeholder byte and the document is parsed again. The
//! byte length does not change, so every position still points into the
//! original source, and the placeholder is turned back into `$` in the tree.

use markdown::mdast::Node;
use markdown::message::Message;
use markdown::ParseOptions;

/// Stands in for a `$` that must not open math. A control character no
/// Markdown construct reacts to; documents that contain one are left alone.
const PLACEHOLDER: u8 = 0x01;

/// Whether `options` parse single-dollar inline math at all.
pub(crate) fn applies(input: &str, options: &ParseOptions) -> bool {
    options.constructs.math_text
        && options.math_text_single_dollar
        && input.contains('$')
        && !input.as_bytes().contains(&PLACEHOLDER)
}

/// Parse with `parse` until no single-dollar inline math breaks the rule.
pub(crate) fn parse_with_rule(
    input: &str,
    mut root: Node,
    mut parse: impl FnMut(&str) -> Result<Node, Message>,
) -> Result<Node, Message> {
    let mut hidden: Vec<usize> = Vec::new();
    loop {
        let mut openers = Vec::new();
        broken_openers(&root, input.as_bytes(), &mut openers);
        openers.retain(|offset| !hidden.contains(offset));
        if openers.is_empty() {
            break;
        }
        hidden.extend(openers);
        let mut bytes = input.as_bytes().to_vec();
        for &offset in &hidden {
            bytes[offset] = PLACEHOLDER;
        }
        let text = String::from_utf8(bytes).expect("an ASCII byte replaced an ASCII byte");
        root = parse(&text)?;
    }
    if !hidden.is_empty() {
        restore(&mut root);
    }
    Ok(root)
}

fn broken_openers(node: &Node, bytes: &[u8], out: &mut Vec<usize>) {
    if let Node::InlineMath(math) = node {
        if let Some(position) = &math.position {
            let (start, end) = (position.start.offset, position.end.offset);
            if breaks_rule(bytes, start, end) {
                out.push(start);
            }
        }
        return;
    }
    for child in node.children().into_iter().flatten() {
        broken_openers(child, bytes, out);
    }
}

/// `bytes[start..end]` is one inline math node, delimiters included.
fn breaks_rule(bytes: &[u8], start: usize, end: usize) -> bool {
    let single = end >= start + 2
        && bytes.get(start) == Some(&b'$')
        && bytes.get(start + 1) != Some(&b'$')
        && bytes.get(end - 1) == Some(&b'$')
        && bytes.get(end - 2) != Some(&b'$');
    if !single {
        return false;
    }
    let space = |b: Option<&u8>| b.is_some_and(u8::is_ascii_whitespace);
    space(bytes.get(start + 1))
        || space(bytes.get(end - 2))
        || bytes.get(end).is_some_and(u8::is_ascii_digit)
}

fn restore(node: &mut Node) {
    let value = match node {
        Node::Text(n) => Some(&mut n.value),
        Node::InlineCode(n) => Some(&mut n.value),
        Node::InlineMath(n) => Some(&mut n.value),
        Node::Html(n) => Some(&mut n.value),
        _ => None,
    };
    if let Some(value) = value {
        if value.as_bytes().contains(&PLACEHOLDER) {
            *value = value.replace(char::from(PLACEHOLDER), "$");
        }
    }
    if let Some(children) = node.children_mut() {
        for child in children {
            restore(child);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::to_mdast_guarded;
    use markdown::mdast::Node;
    use markdown::ParseOptions;

    fn options() -> ParseOptions {
        ParseOptions {
            constructs: markdown::Constructs {
                math_text: true,
                math_flow: true,
                ..markdown::Constructs::mdx()
            },
            ..ParseOptions::mdx()
        }
    }

    /// Inline content of the first paragraph as `text:` / `math:` parts.
    fn parts(input: &str) -> Vec<String> {
        let root = to_mdast_guarded(input, &options()).expect("parses");
        let Some(Node::Paragraph(p)) = root.children().and_then(|c| c.first()) else {
            panic!("{input:?}: {root:?}");
        };
        p.children
            .iter()
            .map(|n| match n {
                Node::Text(t) => format!("text:{}", t.value),
                Node::InlineMath(m) => format!("math:{}", m.value),
                Node::InlineCode(c) => format!("code:{}", c.value),
                other => format!("other:{other:?}"),
            })
            .collect()
    }

    /// R9: prices, formulas and `\$`. The same table is read by the site
    /// build's and zfb-md-wasm's tests.
    #[test]
    fn dollar_rule_table() {
        let table: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/dollar-rule.json")).unwrap();
        for case in table["cases"].as_array().unwrap() {
            let input = case["input"].as_str().unwrap();
            let expected: Vec<String> = case["parts"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| format!("{}:{}", p[0].as_str().unwrap(), p[1].as_str().unwrap()))
                .collect();
            assert_eq!(parts(input), expected, "{input:?}");
        }
    }

    #[test]
    fn positions_still_point_into_the_source() {
        let input = "It costs $5 or $10 and $x$.";
        let root = to_mdast_guarded(input, &options()).unwrap();
        let Some(Node::Paragraph(p)) = root.children().and_then(|c| c.first()) else {
            panic!()
        };
        for child in &p.children {
            let pos = child.position().unwrap();
            let slice = &input[pos.start.offset..pos.end.offset];
            match child {
                Node::Text(t) => assert_eq!(slice, t.value),
                Node::InlineMath(m) => assert_eq!(slice, format!("${}$", m.value)),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn math_off_is_untouched() {
        let input = "It costs $5 or $10.";
        assert_eq!(
            to_mdast_guarded(input, &ParseOptions::mdx()).unwrap(),
            markdown::to_mdast(input, &ParseOptions::mdx()).unwrap()
        );
    }
}
