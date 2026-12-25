//! The `$` rule for inline math (R9 of the 2026-12 plan, #5195), which lives
//! in the patched markdown-rs copy (`third_party/markdown/ZFB-PATCH.md`).
//!
//! Level: unit, markdown text in, mdast out. These tests call the parser
//! every zfb caller goes through, so they cover the patch itself; the site
//! build's and zfb-md-wasm's tests read the same table through their own
//! entry points.

use markdown::mdast::Node;
use markdown::{Constructs, ParseOptions};
use serde_json::Value;
use zfb_md_ast::guarded_parse::to_mdast_guarded;

const TABLE: &str = include_str!("fixtures/dollar-rule.json");
const UPSTREAM_MATH_OFF: &str = include_str!("fixtures/dollar-math-off-upstream.json");

fn with_math(base: ParseOptions) -> ParseOptions {
    ParseOptions {
        constructs: Constructs {
            math_text: true,
            math_flow: true,
            ..base.constructs
        },
        ..base
    }
}

/// GFM with math, and MDX with GFM and math: the two dialects zfb reads.
fn math_dialects() -> [(&'static str, ParseOptions); 2] {
    let mdx = ParseOptions::mdx();
    let mdx_gfm = ParseOptions {
        constructs: Constructs {
            gfm_autolink_literal: true,
            gfm_footnote_definition: true,
            gfm_label_start_footnote: true,
            gfm_strikethrough: true,
            gfm_table: true,
            gfm_task_list_item: true,
            ..mdx.constructs
        },
        ..mdx
    };
    [
        ("gfm", with_math(ParseOptions::gfm())),
        ("mdx", with_math(mdx_gfm)),
    ]
}

/// Text, inline math and inline code leaves in document order.
fn leaves(node: &Node, out: &mut Vec<(String, String)>) {
    match node {
        Node::Text(t) => out.push(("text".into(), t.value.clone())),
        Node::InlineMath(m) => out.push(("math".into(), m.value.clone())),
        Node::InlineCode(c) => out.push(("code".into(), c.value.clone())),
        _ => {
            for child in node.children().into_iter().flatten() {
                leaves(child, out);
            }
        }
    }
}

fn cases() -> Vec<(String, Vec<(String, String)>)> {
    let table: Value = serde_json::from_str(TABLE).unwrap();
    table["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|case| {
            let parts = case["parts"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| (p[0].as_str().unwrap().into(), p[1].as_str().unwrap().into()))
                .collect();
            (case["input"].as_str().unwrap().into(), parts)
        })
        .collect()
}

#[test]
fn dollar_rule_table() {
    for (name, options) in math_dialects() {
        for (input, expected) in cases() {
            let root = to_mdast_guarded(&input, &options).unwrap();
            let mut found = Vec::new();
            leaves(&root, &mut found);
            assert_eq!(found, expected, "{name} {input:?}");
        }
    }
}

/// Every leaf's position is its own source text.
#[test]
fn positions_point_into_the_source() {
    for (name, options) in math_dialects() {
        for (input, _) in cases() {
            let root = to_mdast_guarded(&input, &options).unwrap();
            let mut stack = vec![&root];
            while let Some(node) = stack.pop() {
                let slice = node
                    .position()
                    .map(|p| &input[p.start.offset..p.end.offset]);
                match node {
                    Node::Text(t) => assert_eq!(
                        slice.unwrap().replace("\\$", "$"),
                        t.value,
                        "{name} {input:?}"
                    ),
                    Node::InlineMath(m) => {
                        let slice = slice.unwrap();
                        let fence = if slice.starts_with("$$") { "$$" } else { "$" };
                        assert_eq!(
                            slice,
                            format!("{fence}{}{fence}", m.value),
                            "{name} {input:?}"
                        );
                    }
                    _ => stack.extend(node.children().into_iter().flatten()),
                }
            }
        }
    }
}

/// With math off the patch changes nothing: the trees equal the ones
/// unpatched markdown-rs 1.0.0 returned for the same inputs.
#[test]
fn math_off_matches_upstream_markdown_rs() {
    let golden: Value = serde_json::from_str(UPSTREAM_MATH_OFF).unwrap();
    let cases = golden["cases"].as_array().unwrap();
    assert!(cases.len() >= 2 * self::cases().len());
    for case in cases {
        let input = case["input"].as_str().unwrap();
        let options = match case["options"].as_str().unwrap() {
            "gfm" => ParseOptions::gfm(),
            "mdx" => ParseOptions::mdx(),
            other => panic!("{other}"),
        };
        let mut tree = serde_json::to_value(to_mdast_guarded(input, &options).unwrap()).unwrap();
        strip_positions(&mut tree);
        assert_eq!(tree, case["tree"], "{} {input:?}", case["options"]);
    }
}

fn strip_positions(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove("position");
            map.values_mut().for_each(strip_positions);
        }
        Value::Array(items) => items.iter_mut().for_each(strip_positions),
        _ => {}
    }
}

/// The fields an earlier placeholder approach broke: alt text, titles,
/// URLs, JSX attribute values, and reference and footnote labels that
/// contain `$`. All keep the source's `$` and still connect.
#[test]
fn dollar_signs_outside_text_keep_their_value() {
    let input = "\
![costs $5 or $10](a$1.png \"Price $5 and $x$\") and [go](https://e.com/$x$ \"t $5\")

[shop][ref $5] and [^n$5] and $y$

<A b=\"$5 and $x$\" />

[ref $5]: https://e.com/$1 \"$2 off\"
[^n$5]: Note $5.
";
    let (_, options) = math_dialects().into_iter().nth(1).unwrap();
    let root = to_mdast_guarded(input, &options).unwrap();
    let json = serde_json::to_string(&root).unwrap();
    assert!(!json.contains("\\u0001"), "{json}");

    let mut nodes = Vec::new();
    let mut stack = vec![&root];
    while let Some(node) = stack.pop() {
        nodes.push(node);
        stack.extend(node.children().into_iter().flatten());
    }
    let image = nodes
        .iter()
        .find_map(|n| match n {
            Node::Image(i) => Some(i),
            _ => None,
        })
        .unwrap();
    assert_eq!(image.alt, "costs $5 or $10");
    assert_eq!(image.url, "a$1.png");
    assert_eq!(image.title.as_deref(), Some("Price $5 and $x$"));
    let link = nodes
        .iter()
        .find_map(|n| match n {
            Node::Link(l) => Some(l),
            _ => None,
        })
        .unwrap();
    assert_eq!(link.url, "https://e.com/$x$");
    assert_eq!(link.title.as_deref(), Some("t $5"));
    let reference = nodes
        .iter()
        .find_map(|n| match n {
            Node::LinkReference(r) => Some(r),
            _ => None,
        })
        .expect("[shop][ref $5] connects to its definition");
    assert_eq!(reference.label.as_deref(), Some("ref $5"));
    let definition = nodes
        .iter()
        .find_map(|n| match n {
            Node::Definition(d) => Some(d),
            _ => None,
        })
        .unwrap();
    assert_eq!(definition.url, "https://e.com/$1");
    assert_eq!(definition.title.as_deref(), Some("$2 off"));
    assert!(nodes
        .iter()
        .any(|n| matches!(n, Node::FootnoteReference(f) if f.identifier == "n$5")));
    assert!(nodes
        .iter()
        .any(|n| matches!(n, Node::FootnoteDefinition(f) if f.identifier == "n$5")));
    let attribute = nodes
        .iter()
        .find_map(|n| match n {
            Node::MdxJsxFlowElement(e) => e.attributes.first(),
            _ => None,
        })
        .unwrap();
    let markdown::mdast::AttributeContent::Property(property) = attribute else {
        panic!("{attribute:?}")
    };
    assert_eq!(
        property.value,
        Some(markdown::mdast::AttributeValue::Literal(
            "$5 and $x$".into()
        ))
    );
    let math: Vec<&str> = nodes
        .iter()
        .filter_map(|n| match n {
            Node::InlineMath(m) => Some(m.value.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(math, ["y"], "only $y$ is math");
}
