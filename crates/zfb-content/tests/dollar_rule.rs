//! The `$` rule for inline math (R9 of the 2026-12 plan, #5195), checked
//! through every caller that reads math: the site build's MDX emitter, and
//! the facade's `render_html` / `parse_mdast` that zfb-md-wasm exposes with
//! its `math` option. All read the one table in
//! `crates/zfb-md-ast/tests/fixtures/dollar-rule.json`.
//!
//! Level: unit (pure string in, string or tree out). The emitted JSX is not
//! executed here; its math markup is compared as text.

use markdown::mdast::Node;
use zfb_content::facade::{
    build_pipeline, build_pipeline_for_dialect, parse_mdast, render_html, ParseDialect,
    ParseMdastOptions, PipelineOptions,
};
use zfb_content::{mdx_to_jsx_module, MdxJsxOptions};

struct Case {
    input: String,
    math: Vec<String>,
    parts: Vec<(String, String)>,
}

fn cases() -> Vec<Case> {
    let table: serde_json::Value = serde_json::from_str(include_str!(
        "../../zfb-md-ast/tests/fixtures/dollar-rule.json"
    ))
    .unwrap();
    table["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|case| {
            let parts: Vec<(String, String)> = case["parts"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| (p[0].as_str().unwrap().into(), p[1].as_str().unwrap().into()))
                .collect();
            Case {
                input: case["input"].as_str().unwrap().into(),
                math: parts
                    .iter()
                    .filter(|(kind, _)| kind == "math")
                    .map(|(_, value)| value.clone())
                    .collect(),
                parts,
            }
        })
        .collect()
}

/// Values of `<tag class="language-math math-inline">…</tag>` in order.
fn inline_math(out: &str, open: &str, close: &str) -> Vec<String> {
    let mut values = Vec::new();
    let mut rest = out;
    while let Some(at) = rest.find(open) {
        rest = &rest[at + open.len()..];
        let end = rest.find(close).unwrap();
        values.push(rest[..end].to_string());
        rest = &rest[end..];
    }
    values
}

#[test]
fn site_build_follows_the_dollar_rule() {
    for case in cases() {
        let out = mdx_to_jsx_module(&case.input, MdxJsxOptions::default()).unwrap();
        let found: Vec<String> = inline_math(
            &out,
            "<_components.code class=\"language-math math-inline\">{",
            "}</_components.code>",
        )
        .iter()
        .map(|literal| serde_json::from_str(literal).unwrap())
        .collect();
        assert_eq!(found, case.math, "{:?}:\n{out}", case.input);
    }
}

#[test]
fn render_html_with_math_follows_the_dollar_rule() {
    let options = PipelineOptions {
        math: true,
        ..PipelineOptions::default()
    };
    for dialect in [ParseDialect::Markdown, ParseDialect::Mdx] {
        for case in cases() {
            let mut pipeline = build_pipeline_for_dialect(&options, dialect).unwrap();
            let html = render_html(&mut pipeline, &case.input).unwrap();
            let found = inline_math(
                &html,
                "<code class=\"language-math math-inline\">",
                "</code>",
            );
            assert_eq!(found, case.math, "{dialect:?} {:?}:\n{html}", case.input);
        }
    }
}

#[test]
fn parse_mdast_with_math_follows_the_dollar_rule() {
    for dialect in [ParseDialect::Markdown, ParseDialect::Mdx] {
        for case in cases() {
            let options = ParseMdastOptions {
                dialect,
                math: true,
                ..ParseMdastOptions::default()
            };
            let root = parse_mdast(options, &case.input).unwrap();
            let mut parts = Vec::new();
            leaves(&root, &mut parts);
            assert_eq!(parts, case.parts, "{dialect:?} {:?}", case.input);
        }
    }
}

/// Text, inline math and inline code leaves in document order, as the table
/// lists them.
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

const ISSUE_5195: &str = "Inline $a^2$ here.\n\n$$\nE=mc^2\n$$\n";

#[test]
fn issue_5195_example_with_math_on_and_off() {
    let mut on = build_pipeline(&PipelineOptions {
        math: true,
        ..PipelineOptions::default()
    })
    .unwrap();
    let mut off = build_pipeline(&PipelineOptions::default()).unwrap();
    assert_eq!(
        render_html(&mut on, ISSUE_5195).unwrap(),
        "<p>Inline <code class=\"language-math math-inline\">a^2</code> here.</p>\
         <pre><code class=\"language-math math-display\">E=mc^2</code></pre>"
    );
    // Off: the 10.1.0 output, quoted in #5195.
    assert_eq!(
        render_html(&mut off, ISSUE_5195).unwrap(),
        "<p>Inline $a^2$ here.</p><p>$$\nE=mc^2\n$$</p>"
    );
    // The site build writes the same elements and classes.
    let mdx = mdx_to_jsx_module(ISSUE_5195, MdxJsxOptions::default()).unwrap();
    for markup in [
        r#"<_components.code class="language-math math-inline">{"a^2"}</_components.code>"#,
        r#"<_components.pre><_components.code class="language-math math-display">{"E=mc^2"}</_components.code></_components.pre>"#,
    ] {
        assert!(mdx.contains(markup), "{markup}\n{mdx}");
    }
}

/// The break the rule brings to `.mdx` (docs: markdown-features/math): text
/// between two `$` that is no longer math is MDX again, so a `{` there opens
/// an expression. 10.1.0 read `$5 {or $` as math and built the page.
#[test]
fn mdx_text_that_is_no_longer_math_is_mdx_again() {
    let err = mdx_to_jsx_module("It costs $5 {or $10.\n", MdxJsxOptions::default()).unwrap_err();
    assert!(err.to_string().contains("expression"), "{err}");
    for escaped in [
        "It costs $5 \\{or $10.\n",
        "It costs $5 \\<b or $10.\n",
        "It costs \\$5 {\"or\"} $10.\n",
    ] {
        let out = mdx_to_jsx_module(escaped, MdxJsxOptions::default()).unwrap();
        assert!(!out.contains("math-inline"), "{escaped:?}:\n{out}");
    }
}
