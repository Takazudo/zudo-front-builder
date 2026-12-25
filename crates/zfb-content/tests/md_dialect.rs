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

/// Markdown inside a joined raw HTML run has been through every later step
/// before it is written out as HTML: code is highlighted, the heading has
/// its id and is in `headings`, external links get the configured `rel`, a
/// reference link resolves, math gets its classes and the footnote keeps its
/// number and its entry in the list, all as they are outside `<details>`.
#[test]
fn markdown_inside_raw_html_runs_gets_every_later_step() {
    let body = "## Inside heading\n\n```js\nconst a = 1;\n```\n\nSee [ext](https://example.com), [ref][r] and $x$ and a note[^1].\n\n[r]: https://example.org\n\n[^1]: The note.\n";
    let compile = |src: &str| {
        let mut pipeline = PipelineSpec {
            md_as_markdown: true,
            code_highlight_theme: Some("base16-ocean.dark".to_string()),
            gfm_constructs: zfb_md_ast::ResolvedGfmConstructs::ALL_ON,
            external_links: Some((Default::default(), None)),
            ..PipelineSpec::default()
        }
        .build_pipeline()
        .unwrap();
        let module =
            compile_mdx_to_jsx_module_cached(src, Path::new("a.md"), None, Some(&mut pipeline))
                .unwrap()
                .jsx_source;
        assert_valid_module(&module, src);
        module
    };
    let outside = compile(body);
    let inside = compile(&format!(
        "<details>\n<summary>More</summary>\n\n{body}\n</details>\n"
    ));
    let highlighted =
        r#"<span style=\"color:#b48ead;\">const </span><span style=\"color:#bf616a;\">a </span>"#;
    let footnote_list = r##"<_components.li id="user-content-fn-1"><_components.p>{"The note."}</_components.p><_components.a href="#user-content-fnref-1""##;
    for module in [&outside, &inside] {
        for want in [
            r#"{ depth: 2, slug: "inside-heading", text: "Inside heading" }"#,
            highlighted,
            footnote_list,
        ] {
            assert!(module.contains(want), "missing {want}\n{module}");
        }
    }
    assert!(
        outside.contains(r#"<_components.h2 id="inside-heading">"#),
        "{outside}"
    );
    let details = inside
        .lines()
        .find(|line| line.contains(r#"rawHtml={"<details>"#))
        .unwrap_or_else(|| panic!("no joined <details>\n{inside}"));
    for want in [
        r##"<h2 id=\"inside-heading\">Inside heading<a href=\"#inside-heading\""##,
        highlighted,
        r#"<a href=\"https://example.com\" target=\"_blank\" rel=\"noopener noreferrer\">ext</a>"#,
        r#"<a href=\"https://example.org\" target=\"_blank\" rel=\"noopener noreferrer\">ref</a>"#,
        r#"<code class=\"language-math math-inline\">x</code>"#,
        r##"<sup><a href=\"#user-content-fn-1\" id=\"user-content-fnref-1\" data-footnote-ref=\"\" aria-describedby=\"footnote-label\">1</a></sup>"##,
        "</details>",
    ] {
        assert!(details.contains(want), "missing {want}\n{details}");
    }
}

/// #5339: inside a directive body, a `<details>` split by blank lines was
/// joined on the mdast before headings were collected and code was
/// highlighted, so its code had no highlighting and its heading no id and
/// no `headings` entry. The run is now joined while the directive body is
/// rendered, after both, and matches the same Markdown outside `<details>`.
///
/// The blank line before the closing `:::` is needed: a CommonMark HTML
/// block runs to the next blank line, so a `:::` right below `</details>`
/// is part of the HTML and the directive never closes.
#[test]
fn details_inside_a_directive_body_gets_heading_ids_and_highlighting() {
    let compile = |src: &str| {
        let mut pipeline = PipelineSpec {
            md_as_markdown: true,
            code_highlight_theme: Some("base16-ocean.dark".to_string()),
            features: Some(
                serde_json::from_value(serde_json::json!({ "directives": { "note": "Note" } }))
                    .unwrap(),
            ),
            ..PipelineSpec::default()
        }
        .build_pipeline()
        .unwrap();
        let module =
            compile_mdx_to_jsx_module_cached(src, Path::new("a.md"), None, Some(&mut pipeline))
                .unwrap()
                .jsx_source;
        assert_valid_module(&module, src);
        module
    };
    let body = "## Inside\n\n```js\nconst a = 1;\n```\n";
    let plain = compile(&format!(":::note\n{body}:::\n\n## After\n"));
    let module = compile(&format!(
        ":::note\n<details>\n<summary>More</summary>\n\n{body}\n</details>\n\n:::\n\n## After\n"
    ));
    let highlighted =
        r#"<span style=\"color:#b48ead;\">const </span><span style=\"color:#bf616a;\">a </span>"#;
    for module in [&plain, &module] {
        for want in [
            r#"{ depth: 2, slug: "inside", text: "Inside" }"#,
            r#"{ depth: 2, slug: "after", text: "After" }"#,
            highlighted,
            r#"<_components.h2 id="after">"#,
        ] {
            assert!(module.contains(want), "missing {want}\n{module}");
        }
    }
    let details = module
        .lines()
        .find(|line| line.contains(r#"rawHtml={"<details>"#))
        .unwrap_or_else(|| panic!("no joined <details>\n{module}"));
    assert!(
        details.contains("<Note"),
        "not inside the directive\n{module}"
    );
    for want in [
        r##"<h2 id=\"inside\">Inside<a href=\"#inside\" class=\"hash-link\" aria-label=\"Direct link to Inside\"></a></h2>"##,
        highlighted,
        "</details>",
    ] {
        assert!(details.contains(want), "missing {want}\n{details}");
    }
}
