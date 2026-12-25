//! R8 of the 2026-12 plan (#5282): `markdown.mdDialect: "markdown"` reads
//! `.md` files as CommonMark with raw HTML instead of MDX.
//!
//! Level: the emitted page module. Each case compiles through the same
//! `PipelineSpec` → `compile_mdx_to_jsx_module_cached` path the bundler
//! uses, the module is parsed with SWC so it is valid TSX, and the rendered
//! markup it carries is checked. Executing the module needs V8; the build
//! output is checked by
//! `md_dialect_markdown_builds_plain_markdown_pages_and_entries` in
//! `crates/zfb/tests/markdown_output.rs`.
//!
//! In 10.1.0 every snippet below stops the build except three: `<b>bold</b>`
//! works, `{}` vanishes from the text, and the indented code block becomes a
//! paragraph (reproduced with the published 10.1.0 binary).

#[path = "support/swc_parse.rs"]
mod swc_parse;

use std::path::Path;
use swc_parse::{CompileOptions, SwcPipeline};
use zfb_content::{compile_mdx_to_jsx_module_cached, PipelineSpec};

fn compile(src: &str, file: &str, md_as_markdown: bool) -> Result<String, String> {
    let spec = PipelineSpec {
        md_as_markdown,
        ..PipelineSpec::default()
    };
    let mut pipeline = spec.build_pipeline().unwrap();
    compile_mdx_to_jsx_module_cached(src, Path::new(file), None, Some(&mut pipeline))
        .map(|c| c.jsx_source)
        .map_err(|e| e.to_string())
}

fn assert_valid_module(module: &str, src: &str) {
    let parsed = SwcPipeline::new()
        .compile(module, &CompileOptions::default().with_filename("page.tsx"))
        .unwrap_or_else(|e| panic!("{src:?}: emitted module does not parse: {e}\n{module}"));
    assert_eq!(parsed.code, module);
}

/// The snippets from #1492 part 3, with what the page must contain.
const CASES: &[(&str, &[&str])] = &[
    (
        "See <https://example.com> now.",
        &[
            r#"href="https://example.com""#,
            r#"{"https://example.com"}"#,
        ],
    ),
    (
        "Before <!-- comment --> after.",
        &[r#"{"Before "}<span rawHtml={"<!-- comment -->"} />{" after."}"#],
    ),
    (
        "Line one<br>line two.",
        &[r#"{"Line one"}<span rawHtml={"<br>"} />{"line two."}"#],
    ),
    (
        "An image: <img src=\"/a.png\" alt=\"a\">",
        &[r#"{"An image: "}<span rawHtml={"<img src=\"/a.png\" alt=\"a\">"} />"#],
    ),
    ("I <3 this.", &[r#"{"I <3 this."}"#]),
    ("Use Map<K, V> here.", &[r#"{"Use Map<K, V> here."}"#]),
    ("Hello {name}.", &[r#"{"Hello {name}."}"#]),
    ("Template {{ x }} here.", &[r#"{"Template {{ x }} here."}"#]),
    (
        "<style>\np { color: red; }\n</style>\n\nText.",
        &[r#"rawHtml={"<style>\np { color: red; }\n</style>"}"#],
    ),
    ("## Heading {#id}", &[r#"{"Heading {#id}"}"#]),
    ("Empty {} braces.", &[r#"{"Empty {} braces."}"#]),
    (
        "Intro.\n\n    indented code\n    more\n\nEnd.",
        &[
            "<_components.pre><_components.code>",
            "indented code\\nmore",
        ],
    ),
    (
        "Some <b>bold</b> text.",
        &[r#"{"Some "}<span rawHtml={"<b>bold</b>"} />{" text."}"#],
    ),
    (
        "<details>\n<summary>More</summary>\n\nSome **bold** text.\n\n</details>",
        &[
            r#"<div rawHtml={"<details>\n<summary>More</summary><p>Some <strong>bold</strong> text.</p></details>"} />"#,
        ],
    ),
    (
        "<div align=\"center\">\n\n![logo](/logo.png)\n\n</div>",
        &[
            r#"<div rawHtml={"<div align=\"center\"><p><img src=\"/logo.png\" alt=\"logo\"/></p></div>"} />"#,
        ],
    ),
    (
        "Line<br>see [link](x) and `code`.",
        &[
            r#"<span rawHtml={"<br>"} />"#,
            r#"<_components.a href="x">"#,
            "<_components.code>",
        ],
    ),
    (
        "A <b><i>nested</i></b> run.",
        &[r#"{"A "}<span rawHtml={"<b><i>nested</i></b>"} />{" run."}"#],
    ),
    (
        "<p>\nNever closed\n\nAfter.",
        &[
            r#"rawHtml={"<p>\nNever closed"}"#,
            r#"<_components.p>{"After."}</_components.p>"#,
        ],
    ),
    (
        "| a | b |\n|---|---|\n| <br> | {x} |",
        &["<_components.table>", r#"rawHtml={"<br>"}"#, r#"{"{x}"}"#],
    ),
];

#[test]
fn md_read_as_markdown_builds_every_snippet() {
    for (src, expected) in CASES {
        let module = compile(src, "content/posts/a.md", true)
            .unwrap_or_else(|e| panic!("{src:?} failed with mdDialect markdown: {e}"));
        assert_valid_module(&module, src);
        for want in *expected {
            assert!(module.contains(want), "{src:?}: missing {want}\n{module}");
        }
    }
}

/// With the setting off (the default) `.md` is still MDX: the same
/// snippets fail or lose text exactly as in 10.1.0.
#[test]
fn md_stays_mdx_when_the_setting_is_off() {
    let mut failed = 0;
    for (src, _) in CASES {
        if compile(src, "content/posts/a.md", false).is_err() {
            failed += 1;
        }
    }
    assert!(failed >= 9, "only {failed} snippets fail as MDX");
    let indented = compile(CASES[11].0, "content/posts/a.md", false).unwrap();
    assert!(!indented.contains("<_components.pre>"), "{indented}");
}

/// `.mdx` is always MDX, with or without the setting, byte for byte.
#[test]
fn mdx_is_unchanged_by_the_setting() {
    let src = "import { X } from './x';\n\n# Title\n\n<X a={1}>hi</X> and {1 + 1}\n";
    assert_eq!(
        compile(src, "content/posts/a.mdx", true).unwrap(),
        compile(src, "content/posts/a.mdx", false).unwrap()
    );
    assert!(compile(
        "See <https://example.com> now.",
        "content/posts/a.mdx",
        true
    )
    .is_err());
}

/// The setting changes the compile-cache fingerprint, so a cached MDX
/// compile of a `.md` page is never served after switching it on.
#[test]
fn the_setting_is_part_of_the_cache_fingerprint() {
    let fingerprint = |md_as_markdown| {
        PipelineSpec {
            md_as_markdown,
            ..PipelineSpec::default()
        }
        .build_pipeline()
        .unwrap()
        .config_fingerprint()
    };
    assert_ne!(fingerprint(true), fingerprint(false));
}

/// The `.md` pages `zfb new` ships compile as plain Markdown with each
/// template's markdown settings (basic-blog turns on GitHub alerts, code
/// enrichment and the heading-marker TOC).
#[test]
fn template_md_pages_compile_as_plain_markdown() {
    let basic_blog_features = serde_json::json!({
        "githubAlerts": true,
        "codeEnrichment": {},
        "headingMarkerToc": true,
    });
    let pages: &[(&str, &str, bool)] = &[
        (
            "content/blog/markdown-showcase.md",
            include_str!("../../zfb/templates/basic-blog/content/blog/markdown-showcase.md"),
            true,
        ),
        (
            "content/blog/styling-with-zudo-wind.md",
            include_str!("../../zfb/templates/basic-blog/content/blog/styling-with-zudo-wind.md"),
            true,
        ),
        (
            "pages/about.md",
            include_str!("../../zfb/templates/node-free/pages/about.md"),
            false,
        ),
        (
            "content/posts/hello.md",
            include_str!("../../zfb/templates/node-free/content/posts/hello.md"),
            false,
        ),
        (
            "content/posts/second.md",
            include_str!("../../zfb/templates/node-free/content/posts/second.md"),
            false,
        ),
    ];
    for (file, source, basic_blog) in pages {
        let body = match source.strip_prefix("---\n") {
            Some(rest) => &rest[rest.find("\n---\n").unwrap() + 5..],
            None => source,
        };
        let mut spec = PipelineSpec {
            md_as_markdown: true,
            ..PipelineSpec::default()
        };
        if *basic_blog {
            spec.gfm_constructs.task_list_item = true;
            spec.gfm_constructs.footnote_definition = true;
            spec.features = Some(serde_json::from_value(basic_blog_features.clone()).unwrap());
        }
        let mut pipeline = spec.build_pipeline().unwrap();
        let module =
            compile_mdx_to_jsx_module_cached(body, Path::new(file), None, Some(&mut pipeline))
                .unwrap_or_else(|e| panic!("{file}: {e}"))
                .jsx_source;
        assert_valid_module(&module, file);
        let as_mdx = {
            let mut spec = spec;
            spec.md_as_markdown = false;
            let mut pipeline = spec.build_pipeline().unwrap();
            compile_mdx_to_jsx_module_cached(body, Path::new(file), None, Some(&mut pipeline))
                .unwrap()
                .jsx_source
        };
        if *file == "content/blog/markdown-showcase.md" {
            assert!(
                module.contains("Note"),
                "GitHub alert still renders\n{module}"
            );
        }
        // The templates use no MDX-only or HTML-only syntax, so both
        // readings give the same page.
        assert_eq!(module, as_mdx, "{file}");
    }
}

/// Directive bodies are parsed again by the directives plugin; in a plain
/// `.md` file they are plain Markdown too, so `<br>`, `{name}` and a
/// comment survive instead of falling back to flat text. Attributes in
/// braces on the directive line still work.
#[test]
fn directive_bodies_in_plain_md_are_plain_markdown() {
    let spec = |md_as_markdown| PipelineSpec {
        md_as_markdown,
        features: Some(
            serde_json::from_value(serde_json::json!({ "directives": { "note": "Note" } }))
                .unwrap(),
        ),
        ..PipelineSpec::default()
    };
    let src = ":::note{title=\"Hi\"}\n\nLine<br>two and {name} <!-- c -->.\n\n:::\n";
    let mut pipeline = spec(true).build_pipeline().unwrap();
    let module =
        compile_mdx_to_jsx_module_cached(src, Path::new("a.md"), None, Some(&mut pipeline))
            .unwrap()
            .jsx_source;
    assert_valid_module(&module, src);
    for want in [
        "<Note",
        r#"title="Hi""#,
        r#"<span rawHtml={"<br>"} />"#,
        "two and &#123;name&#125; ",
        r#"<span rawHtml={"<!-- c -->"} />"#,
    ] {
        assert!(module.contains(want), "missing {want}\n{module}");
    }
    // The same body in `.mdx` is still read as MDX.
    let mut pipeline = spec(true).build_pipeline().unwrap();
    let mdx = compile_mdx_to_jsx_module_cached(src, Path::new("a.mdx"), None, Some(&mut pipeline));
    assert!(mdx.map_or(true, |c| !c.jsx_source.contains(r#"rawHtml={"<br>"}"#)));
}

/// A `.md` file included with `:::include` is plain Markdown when the
/// project reads `.md` that way, from a `.md` or an `.mdx` page.
#[test]
fn included_md_files_follow_the_setting() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("public")).unwrap();
    std::fs::write(root.join("snippet.md"), "Shared<br>snippet {x}.\n").unwrap();
    for host in ["page.md", "page.mdx"] {
        let spec = PipelineSpec {
            md_as_markdown: true,
            features: Some(
                serde_json::from_value(serde_json::json!({ "transclude": {} })).unwrap(),
            ),
            build_context_roots: Some((root.to_path_buf(), root.join("public"))),
            ..PipelineSpec::default()
        };
        let mut pipeline = spec.build_pipeline().unwrap();
        let src = ":::include{file=\"./snippet.md\"}\n";
        let module =
            compile_mdx_to_jsx_module_cached(src, &root.join(host), None, Some(&mut pipeline))
                .unwrap_or_else(|e| panic!("{host}: {e}"))
                .jsx_source;
        assert_valid_module(&module, host);
        for want in [r#"<span rawHtml={"<br>"} />"#, r#"{"snippet {x}."}"#] {
            // `:::include{…}` in a plain `.md` page is text with braces;
            // in `.mdx` the braces are the usual expression form.
            assert!(module.contains(want), "{host}: missing {want}\n{module}");
        }
    }
}

/// The compile cache keys `.md` apart from `.mdx` when the setting is on:
/// the same body compiles differently in the two.
#[test]
fn cache_keeps_md_and_mdx_apart() {
    let cache = zfb_content::MdxModuleCache::default();
    let mut pipeline = PipelineSpec {
        md_as_markdown: true,
        ..PipelineSpec::default()
    }
    .build_pipeline()
    .unwrap();
    let src = "A {1} b.\n";
    let md =
        compile_mdx_to_jsx_module_cached(src, Path::new("a.md"), Some(&cache), Some(&mut pipeline))
            .unwrap()
            .jsx_source;
    let mdx = compile_mdx_to_jsx_module_cached(
        src,
        Path::new("b.mdx"),
        Some(&cache),
        Some(&mut pipeline),
    )
    .unwrap()
    .jsx_source;
    assert!(md.contains(r#"{"A {1} b."}"#), "{md}");
    assert!(!mdx.contains(r#"{"A {1} b."}"#), "{mdx}");
}
