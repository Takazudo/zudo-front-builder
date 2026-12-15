mod common;

use std::collections::BTreeMap;
use zudo_wind::{compile, explain, extract_candidates, BreakpointConfig, SourceKind, WindConfig};

#[test]
fn container_only_uses_explicit_breakpoints_in_numeric_order() {
    let mut input = common::input(&["container", "container"]);
    input.config = WindConfig::default();
    let base = compile(&input);
    assert!(base.diagnostics.is_empty(), "{:?}", base.diagnostics);
    assert_eq!(base.parts.utilities, ".container {\n  width: 100%;\n}\n");
    input.config.breakpoints = BTreeMap::from([
        ("lg".into(), BreakpointConfig { min_width_px: 1024 }),
        ("md".into(), BreakpointConfig { min_width_px: 768 }),
    ]);
    let result = compile(&input);
    assert_eq!(
        result.parts.utilities,
        concat!(
            ".container {\n  width: 100%;\n}\n",
            "@media (min-width: 768px) {\n  .container {\n    max-width: 768px;\n  }\n}\n",
            "@media (min-width: 1024px) {\n  .container {\n    max-width: 1024px;\n  }\n}\n",
        )
    );
    input.config.breakpoints.remove("md");
    assert!(!compile(&input).stylesheet.contains("768px"));
    input.config.breakpoints.clear();
    assert_eq!(compile(&input), base);
}

#[test]
fn widths_respect_outer_variants_and_explicit_sizing() {
    let mut input = common::input(&["max-w-none", "w-auto", "container", "sm:hover:container"]);
    let result = compile(&input);
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    let css = &result.parts.utilities;
    let (base, responsive) = css
        .split_once("@media (min-width: 640px) and (hover: hover) {")
        .unwrap();
    let last = base.rfind("max-width: 1280px;").unwrap();
    assert!(last < base.find("width: auto;").unwrap());
    assert!(last < base.find("max-width: none;").unwrap());
    assert_eq!(
        responsive.matches(r".sm\:hover\:container:hover {").count(),
        3
    );
    assert!(responsive.contains("max-width: 1280px;"));
    lightningcss::stylesheet::StyleSheet::parse(css, Default::default()).unwrap();
    input.candidates.reverse();
    assert_eq!(compile(&input), result);
}

#[test]
fn named_containment_is_escaped_and_normal_resets_the_type() {
    let mut input = common::input(&[
        "@container/card",
        "@container-normal",
        "sm:@container-size/sidebar",
        "@container",
    ]);
    let result = compile(&input);
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    let css = &result.parts.utilities;
    assert!(
        css.contains(
            r".\@container\/card {
  container-type: inline-size;
  container-name: card;
}"
        ),
        "{css}"
    );
    assert!(css.contains(r".sm\:\@container-size\/sidebar {"), "{css}");
    assert!(css.contains("container-type: size;"));
    assert!(css.contains("container-name: sidebar;"));
    assert!(
        css.find("container-name: card;").unwrap() < css.find("container-type: normal;").unwrap()
    );
    assert_eq!(css.matches("container-name:").count(), 2);
    input.candidates.reverse();
    assert_eq!(compile(&input), result);

    let explanation = explain("@container-normal/Hero_2", &input.config);
    assert_eq!(
        explanation.declarations.len(),
        2,
        "{:?}",
        explanation.diagnostics
    );
    assert_eq!(explanation.declarations[0].value, "normal");
    assert_eq!(explanation.declarations[1].value, "Hero_2");
    for name in ["記事", "none", "side-panel"] {
        let named = explain(&format!("@container/{name}"), &input.config);
        assert_eq!(named.declarations[1].value, name);
    }
}

#[test]
fn class_attributes_and_literal_extraction_preserve_container_names() {
    for (kind, source) in [
        (
            SourceKind::Html,
            r#"<section class="container @container/card sm:@container-size/side-panel"></section>"#,
        ),
        (
            SourceKind::Jsx,
            r#"const view = <section className="container @container/card sm:@container-size/side-panel"/>"#,
        ),
        (
            SourceKind::Tsx,
            r#"const view = <section className="container @container/card sm:@container-size/side-panel"/>"#,
        ),
        (
            SourceKind::Ts,
            r#"const sizes = "container @container/card sm:@container-size/side-panel";"#,
        ),
    ] {
        let extracted = extract_candidates(source.as_bytes(), kind);
        for name in [
            "container",
            "@container/card",
            "sm:@container-size/side-panel",
        ] {
            assert!(
                extracted.candidates.iter().any(|c| c.text == name),
                "{kind:?}: {extracted:?}"
            );
        }
    }
}

#[test]
fn malformed_container_names_and_unsupported_types_cannot_write_css() {
    for name in [
        "@container/",
        "@container/foo/bar",
        "@container/-",
        "@container/1foo",
        "@container/123",
        "@container/foo.bar",
        "@container/and",
        "@container/Not",
        "@container/foo;top:0",
        "@container/initial",
        "@container-size/or",
        "@container-inline-size",
        "container/card",
        "container/2",
        "-@container",
        "-container",
        "@container/var(--x)",
    ] {
        let result = compile(&common::input(&[name]));
        assert!(
            result.parts.utilities.is_empty(),
            "{name}: {}",
            result.parts.utilities
        );
    }
}
