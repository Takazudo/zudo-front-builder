//! zfb#5127: with `stripMdExt` on, `.md` links nested in a registered
//! directive, a hand-written MDX component, or a GitHub alert are rewritten
//! on the MDX compile path, exactly like top-level links.
//!
//! The hast-phase `StripMdExtensionPlugin` cannot see those links: every
//! MDX-JSX-shaped node (directives and alerts become one too) collapses to
//! an opaque `JsxRaw` leaf before the hast visitors run.

use std::collections::HashMap;

use zfb_content::mdx_jsx_emit::{mdx_to_jsx_module_with_pipeline, MdxJsxOptions};
use zfb_content::pipeline::Pipeline;
use zfb_md_ast::{DirectiveSpec, FeatureToggle, MarkdownFeaturesConfig};

fn compile(src: &str, strip: bool) -> String {
    let mut directives = HashMap::new();
    directives.insert("note".to_string(), DirectiveSpec::Short("Note".into()));
    let features = MarkdownFeaturesConfig {
        directives: Some(directives),
        github_alerts: Some(FeatureToggle::Bool(true)),
        ..Default::default()
    };
    let mut p = Pipeline::with_defaults_and_features(&features);
    if strip {
        p.add_strip_md_ext();
    }
    mdx_to_jsx_module_with_pipeline(src, MdxJsxOptions::default(), &mut p).unwrap()
}

#[test]
fn directive_link_is_stripped() {
    let jsx = compile(":::note\n[dir](./guide.md#part)\n:::\n", true);
    assert!(jsx.contains(r#"href="./guide/#part""#), "{jsx}");
    assert!(!jsx.contains(".md"), "{jsx}");
}

#[test]
fn mdx_component_link_is_stripped() {
    let jsx = compile("<Note>\n\n[jsx](../other.mdx?x=1)\n\n</Note>\n", true);
    assert!(jsx.contains(r#"href="../other/?x=1""#), "{jsx}");
}

#[test]
fn github_alert_link_is_stripped() {
    let jsx = compile("> [!NOTE]\n> [alert](./guide.md)\n", true);
    assert!(jsx.contains(r#"href="./guide/""#), "{jsx}");
}

#[test]
fn nested_link_matches_the_top_level_rewrite() {
    let top = compile("[x](./a/b.md)\n", true);
    let nested = compile("<Note>\n\n[x](./a/b.md)\n\n</Note>\n", true);
    assert!(top.contains(r#"href="./a/b/""#), "{top}");
    assert!(nested.contains(r#"href="./a/b/""#), "{nested}");
}

#[test]
fn external_and_flag_off_links_are_untouched() {
    let jsx = compile(
        "<Note>\n\n[ext](https://example.org/x.md)\n\n</Note>\n",
        true,
    );
    assert!(jsx.contains("https://example.org/x.md"), "{jsx}");
    let jsx = compile(":::note\n[dir](./guide.md)\n:::\n", false);
    assert!(
        jsx.contains(r#"href="./guide.md""#),
        "stripMdExt off: {jsx}"
    );
}
