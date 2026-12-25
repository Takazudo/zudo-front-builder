//! zfb#5122: braced `{attrs}` on registered directives through the REAL
//! MDX JSX-emit path.
//!
//! MDX parsing turns `{title="Custom"}` into an `MdxTextExpression`, so a
//! directive paragraph reaches the directive visitor as `Text` +
//! `MdxTextExpression` rather than the single `Text` node that the
//! registry's hand-built unit tests use. Before the fix the expression was
//! emitted verbatim as `{title="Custom"}`, which evaluates `title` as a
//! free variable at render time (`ReferenceError: title is not defined`).
//!
//! The inputs are the three documented shapes from
//! `docs/.../markdown-features/directives.mdx` plus the `:::note{title=…}` form.

use std::collections::HashMap;

use zfb_content::mdx_jsx_emit::{mdx_to_jsx_module_with_pipeline, MdxJsxOptions};
use zfb_content::pipeline::Pipeline;
use zfb_md_ast::{DirectiveFullSpec, DirectiveSpec, DirectiveSpecKind, MarkdownFeaturesConfig};

fn pipeline() -> Pipeline {
    let mut directives = HashMap::new();
    directives.insert("note".to_string(), DirectiveSpec::Short("Note".into()));
    directives.insert(
        "callout".to_string(),
        DirectiveSpec::Short("Callout".into()),
    );
    directives.insert(
        "youtube".to_string(),
        DirectiveSpec::Full(DirectiveFullSpec {
            component: "Youtube".into(),
            kind: Some(DirectiveSpecKind::Leaf),
            title_from_label: None,
        }),
    );
    directives.insert(
        "badge".to_string(),
        DirectiveSpec::Full(DirectiveFullSpec {
            component: "Badge".into(),
            kind: Some(DirectiveSpecKind::Text),
            title_from_label: Some(false),
        }),
    );
    let features = MarkdownFeaturesConfig {
        directives: Some(directives),
        ..Default::default()
    };
    let mut p = Pipeline::with_defaults_and_features(&features);
    p.set_build_context_roots("/proj".into(), "/proj/public".into());
    p
}

fn compile(input: &str) -> (String, Vec<String>) {
    let mut p = pipeline();
    let opts = MdxJsxOptions::default()
        .with_filename("content/a.mdx".to_string())
        .with_source_path("/proj/content/a.mdx");
    let jsx = mdx_to_jsx_module_with_pipeline(input, opts, &mut p).expect("compile must succeed");
    let diags = p
        .take_markdown_diagnostics()
        .iter()
        .map(|d| format!("{d:?}"))
        .collect();
    (jsx, diags)
}

fn assert_no_free_expression(jsx: &str, key: &str) {
    assert!(
        !jsx.contains(&format!("{{{key}=")),
        "attribute `{key}` leaked as a JSX expression (evaluates a free variable): {jsx}"
    );
}

#[test]
fn container_with_braced_title_attr() {
    let (jsx, diags) = compile(":::note{title=\"Custom\"}\n\nBody text.\n\n:::\n");
    assert_no_free_expression(&jsx, "title");
    assert!(
        jsx.contains("<Note") && jsx.contains("title=\"Custom\""),
        "container opener must carry title=\"Custom\": {jsx}"
    );
    assert!(jsx.contains("Body text."), "{jsx}");
    assert!(!jsx.contains(":::"), "no literal fence leaks: {jsx}");
    assert!(diags.is_empty(), "{diags:#?}");
}

#[test]
fn collapsed_container_with_braced_attr() {
    let (jsx, diags) = compile(":::callout{tone=\"info\"}\nBody content.\n:::\n");
    assert_no_free_expression(&jsx, "tone");
    assert!(
        jsx.contains("<Callout") && jsx.contains("tone=\"info\""),
        "{jsx}"
    );
    assert!(!jsx.contains(":::"), "{jsx}");
    assert!(diags.is_empty(), "{diags:#?}");
}

#[test]
fn leaf_with_label_and_braced_attrs() {
    let (jsx, diags) = compile("::youtube[Intro to zfb]{id=\"abc123\" start=\"42\"}\n");
    assert_no_free_expression(&jsx, "id");
    assert!(
        jsx.contains("<Youtube")
            && jsx.contains("title=\"Intro to zfb\"")
            && jsx.contains("id=\"abc123\"")
            && jsx.contains("start=\"42\""),
        "{jsx}"
    );
    assert!(!jsx.contains("::youtube"), "{jsx}");
    assert!(diags.is_empty(), "{diags:#?}");
}

#[test]
fn text_directive_with_braced_attr() {
    let (jsx, diags) = compile("The new feature is :badge[new]{tone=\"green\"} now in beta.\n");
    assert_no_free_expression(&jsx, "tone");
    assert!(
        jsx.contains("<Badge") && jsx.contains("tone=\"green\""),
        "{jsx}"
    );
    assert!(jsx.contains("now in beta."), "{jsx}");
    assert!(!jsx.contains(":badge"), "{jsx}");
    assert!(diags.is_empty(), "{diags:#?}");
}
