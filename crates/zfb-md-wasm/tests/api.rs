//! Native (rlib) integration tests for the `zfb-md-wasm` JSON API
//! (zfb#1576, epic zfb#1572).
//!
//! Test plan (declared per project testing discipline):
//! - **Level**: 1 (unit/logic). The crate is a pure `&str → String`
//!   transform; every assertion here is a JSON/string comparison against
//!   in-memory output on the host triple. No DOM, no build artifact, no
//!   process/browser.
//! - **Why level 1**: the API contract is "source + options JSON in,
//!   result JSON out" — a pure function boundary shared byte-for-byte
//!   between the rlib (tested here) and the cdylib (compiled for
//!   wasm32-unknown-unknown, verified at build level by `cargo
//!   check`/`clippy --target wasm32-unknown-unknown`).
//! - **What's covered**: both API tiers on fixtures with YAML
//!   frontmatter (values asserted, not just shape); the diagnostics
//!   contract for malformed MDX, malformed options JSON, unknown syntect
//!   theme names, YAML frontmatter errors, and non-markdown filenames;
//!   frontmatter-line-offset arithmetic on parse positions; the
//!   owned JSX imports and rejected `jsxRuntime`; `version()`'s dev-build manifest fallback.
//! - **Blind spots** (explicitly NOT covered here): executing the
//!   compiled wasm artifact (Node/browser instantiation is the npm
//!   package's scope, zfb#1577); panic-freedom under adversarial fuzzed
//!   input (follow-up noted in README); runtime behaviour of the emitted
//!   JS (zfb-render's own tests cover the SWC pipeline).

#[cfg(feature = "highlight")]
use std::collections::BTreeMap;

#[cfg(any(feature = "render", feature = "parse", feature = "highlight"))]
use serde_json::Value;

#[cfg(all(feature = "compile", feature = "render", feature = "parse"))]
#[derive(Debug, serde::Deserialize)]
struct DiagnosticFixtureManifest {
    fixtures: Vec<DiagnosticFixture>,
}

#[cfg(all(feature = "compile", feature = "render", feature = "parse"))]
#[derive(Debug, serde::Deserialize)]
struct DiagnosticFixture {
    slug: String,
    source: String,
    options: Value,
    line: u64,
    column: u64,
}

#[cfg(all(feature = "compile", feature = "render", feature = "parse"))]
fn diagnostic_fixtures() -> Vec<DiagnosticFixture> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/parse-to-ast/diagnostics.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("reading {}: {error}", path.display()));
    serde_json::from_str::<DiagnosticFixtureManifest>(&text)
        .unwrap_or_else(|error| panic!("parsing {}: {error}", path.display()))
        .fixtures
}
#[cfg(feature = "highlight")]
use zfb_content::syntect_highlight::Highlighter;

#[cfg(any(feature = "render", feature = "parse", feature = "highlight"))]
fn parse(result: String) -> Value {
    serde_json::from_str(&result).expect("API output is always a JSON document")
}

// Each API tier is gated by its matching additive capability. The default
// `pipeline` alias enables all four; a no-feature test build retains only
// the unconditional `version` test.
#[cfg(feature = "compile")]
const MDX_FIXTURE: &str = "---\n\
title: Hello WASM\n\
tags:\n\
\x20 - rust\n\
\x20 - wasm\n\
draft: false\n\
---\n\
\n\
> [!NOTE]\n\
> Stay on the happy path.\n\
\n\
<Card label=\"pinned\" />\n\
\n\
The answer is {6 * 7}.\n";

#[cfg(feature = "compile")]
const MDX_OPTIONS: &str =
    r#"{"filename":"post.mdx","pipeline":{"features":{"githubAlerts":true}}}"#;

// ── compile tier ────────────────────────────────────────────────────────────

#[cfg(feature = "compile")]
#[test]
fn compile_full_fixture_emits_mdx_content_module() {
    let out = parse(zfb_md_wasm::compile(MDX_FIXTURE, MDX_OPTIONS));

    let code = out["code"].as_str().expect("code is a string on success");
    assert!(
        code.contains("export default function MDXContent"),
        "compiled module must default-export MDXContent, got:\n{code}"
    );
    assert!(
        code.contains("@takazudo/zfb/zudo-react/jsx-runtime"),
        "owned JSX runtime import missing:\n{code}"
    );
    // The PascalCase component comes from the caller's `components` prop,
    // guarded by an explicit throw.
    assert!(
        code.contains("MDX requires `Card` to be passed via the `components` prop"),
        "PascalCase component guard missing:\n{code}"
    );
    // githubAlerts rewrites `> [!NOTE]` into a `<Note>` component instead
    // of a plain blockquote.
    assert!(
        code.contains("MDX requires `Note` to be passed via the `components` prop"),
        "githubAlerts must turn the alert into a Note component:\n{code}"
    );
    assert!(
        !code.contains("blockquote"),
        "alert blockquote must be fully rewritten:\n{code}"
    );
    // The MDX expression is emitted verbatim (no constant folding).
    assert!(
        code.contains("6 * 7"),
        "expression must survive into the JS:\n{code}"
    );
    // No leftover JSX syntax.
    assert!(!code.contains("<Card"), "JSX must be desugared:\n{code}");

    // Frontmatter VALUES (not just shape).
    assert_eq!(out["frontmatter"]["title"], "Hello WASM");
    assert_eq!(out["frontmatter"]["tags"][0], "rust");
    assert_eq!(out["frontmatter"]["tags"][1], "wasm");
    assert_eq!(out["frontmatter"]["draft"], false);

    assert_eq!(out["diagnostics"].as_array().map(Vec::len), Some(0));
}

#[cfg(feature = "compile")]
#[test]
fn compile_rejects_removed_jsx_runtime_option() {
    let out = parse(zfb_md_wasm::compile("hello\n", r#"{"jsxRuntime":"react"}"#));
    assert_eq!(out["code"], Value::Null);
    assert_eq!(out["diagnostics"][0]["source"], "options");
    assert!(out["diagnostics"][0]["message"]
        .as_str()
        .unwrap()
        .contains("jsxRuntime"));
}

#[cfg(feature = "compile")]
#[test]
fn compile_malformed_mdx_returns_structured_markdown_diagnostic() {
    // Frontmatter occupies file lines 1–3; the unclosed `<Card>` element
    // makes markdown-rs fail at end of file — body line 4, file line 7.
    let src = "---\ntitle: x\n---\n<Card>\n\nsome text\n";
    let out = parse(zfb_md_wasm::compile(src, r#"{"filename":"bad.mdx"}"#));

    assert_eq!(out["code"], Value::Null);
    // Frontmatter extracted before the parse failure is still returned.
    assert_eq!(out["frontmatter"]["title"], "x");
    let diag = &out["diagnostics"][0];
    assert_eq!(diag["severity"], "error");
    assert_eq!(diag["source"], "markdown");
    assert!(
        diag["message"]
            .as_str()
            .is_some_and(|m| m.contains("closing tag")),
        "message must describe the failure: {diag}"
    );
    // Positions are shifted back into original-source coordinates
    // (markdown-rs reported body line 4; the 3 frontmatter lines are
    // added back).
    assert_eq!(diag["line"], 7);
    assert_eq!(diag["column"], 1);
}

#[cfg(feature = "compile")]
#[test]
fn compile_unclosed_expression_reports_shifted_position() {
    let src = "---\ntitle: x\n---\n\nvalue is {1 +\n";
    let out = parse(zfb_md_wasm::compile(src, "{}"));
    let diag = &out["diagnostics"][0];
    assert_eq!(diag["source"], "markdown");
    // Body line 2 + 3 frontmatter lines = file line 5.
    assert_eq!(diag["line"], 5);
    assert_eq!(diag["column"], 14);
}

#[cfg(all(feature = "compile", feature = "render", feature = "parse"))]
#[test]
fn markdown_diagnostics_use_original_source_utf16_coordinates_for_every_entrypoint() {
    for fixture in diagnostic_fixtures() {
        let options = serde_json::to_string(&fixture.options).expect("fixture options serialize");
        let outputs = [
            (
                "compile",
                parse(zfb_md_wasm::compile(&fixture.source, &options)),
            ),
            (
                "renderHtml",
                parse(zfb_md_wasm::render_html(&fixture.source, &options)),
            ),
            (
                "parseToAst",
                parse(zfb_md_wasm::parse_to_ast(&fixture.source, &options)),
            ),
        ];
        for (entrypoint, out) in outputs {
            let diag = &out["diagnostics"][0];
            assert_eq!(
                diag["source"], "markdown",
                "{} through {entrypoint}: {out}",
                fixture.slug
            );
            assert_eq!(
                diag["line"], fixture.line,
                "{} through {entrypoint}: {diag}",
                fixture.slug
            );
            assert_eq!(
                diag["column"], fixture.column,
                "{} through {entrypoint}: {diag}",
                fixture.slug
            );
        }
    }
}

// ── renderHtml tier ─────────────────────────────────────────────────────────

#[cfg(feature = "render")]
#[test]
fn render_html_full_fixture_with_frontmatter() {
    let src = "---\ntitle: Doc\ncount: 3\n---\n\n# Heading\n\nSome **bold** text.\n";
    let out = parse(zfb_md_wasm::render_html(src, "{}"));

    assert_eq!(
        out["html"], "<h1>Heading</h1><p>Some <strong>bold</strong> text.</p>",
        "expected the exact serialized HTML fragment"
    );
    // Frontmatter VALUES (not just shape).
    assert_eq!(out["frontmatter"]["title"], "Doc");
    assert_eq!(out["frontmatter"]["count"], 3);
    assert_eq!(out["diagnostics"].as_array().map(Vec::len), Some(0));
}

// #5353: MDX ESM is module code, as in `compile` and `zfb build`, so the HTML
// leaves it out; a paragraph that only starts with the word stays text, and
// Markdown mode has no ESM at all.
#[cfg(feature = "render")]
#[test]
fn render_html_mdx_leaves_esm_out_and_keeps_prose() {
    let mdx = r#"{"dialect":"mdx"}"#;
    let html = |src: &str, options: &str| {
        let out = parse(zfb_md_wasm::render_html(src, options));
        assert_eq!(
            out["diagnostics"].as_array().map(Vec::len),
            Some(0),
            "{src}"
        );
        out["html"].as_str().unwrap().to_string()
    };
    assert_eq!(html("export const x = 1;\n\n# Hi\n", mdx), "<h1>Hi</h1>");
    assert_eq!(
        html(
            "import { A } from \"./a\"\nimport B from './b'\n\n# Hi\n\nexport default function Layout({ children }) {\n  return <main>{children}</main>\n}\n",
            mdx
        ),
        "<h1>Hi</h1>"
    );
    assert_eq!(
        html(
            "export const meta = {\n  a: 1,\n\n  b: 2,\n}\n\n# Hi\n",
            mdx
        ),
        "<h1>Hi</h1>",
        "a blank line inside an open statement keeps it one block"
    );
    // A statement that never closes ends at the first blank line and is
    // read as text, where its `{` is an unclosed MDX expression: the same
    // error as before #5353, never a silent drop of the rest.
    let unclosed = parse(zfb_md_wasm::render_html(
        "export const x = {\n\n# Hi\n\nMore text.\n",
        mdx,
    ));
    assert_eq!(unclosed["html"], Value::Null);
    assert_eq!(unclosed["diagnostics"][0]["severity"], "error");
    assert_eq!(unclosed["diagnostics"][0]["line"], 1);
    let unclosed_paren = html("export const x = (\n\n# Hi\n\nMore text.\n", mdx);
    assert_eq!(
        unclosed_paren, "<p>export const x = (</p><h1>Hi</h1><p>More text.</p>",
        "a statement that never closes is printed and keeps the rest"
    );
    assert_eq!(
        html(
            "export const A = () => { return <p>it's</p> }\n\n# Hi\n\nexport const re = /[(]/\n\nMore text.\n",
            mdx
        ),
        "<h1>Hi</h1><p>More text.</p>"
    );
    for prose in [
        "export default values to a CSV file.",
        "import apples, oranges and pears.",
        "export const values to JSON.",
        "export function calls are logged.",
        "export class names as strings.",
    ] {
        assert_eq!(html(&format!("{prose}\n"), mdx), format!("<p>{prose}</p>"));
    }
    let control = html("Plain **prose**.\n\n- a\n", mdx);
    assert!(
        control.starts_with("<p>Plain <strong>prose</strong>.</p>"),
        "{control}"
    );
    assert_eq!(
        html("export your **data** as CSV.\n\n- a\n", mdx),
        control.replace(
            "Plain <strong>prose</strong>.",
            "export your <strong>data</strong> as CSV."
        ),
    );
    assert_eq!(
        html("export const x = 1;\n\n# Hi\n", r#"{"dialect":"markdown"}"#),
        "<p>export const x = 1;</p><h1>Hi</h1>"
    );
}

#[cfg(feature = "render")]
#[test]
fn render_html_preserves_directive_and_alert_body_markup() {
    let src = "# Title\n\n\
:::note[Heads up]\n\
First paragraph with **bold**, `code` and a [link](./other.md).\n\
\n\
Second paragraph.\n\
:::\n\
\n\
> [!IMPORTANT]\n\
> Alert body with *emphasis*.\n";
    let options = r#"{
        "filename": "preview.mdx",
        "pipeline": {
            "features": {
                "directives": { "note": "Note" },
                "githubAlerts": true
            }
        }
    }"#;

    let out = parse(zfb_md_wasm::render_html(src, options));

    assert_eq!(
        out["html"],
        concat!(
            "<h1>Title</h1>",
            "<Note title=\"Heads up\">",
            "<p>First paragraph with <strong>bold</strong>, <code>code</code> and ",
            "a <a href=\"./other.md\">link</a>.</p>",
            "<p>Second paragraph.</p>",
            "</Note>",
            "<Important><p>Alert body with <em>emphasis</em>.</p></Important>"
        ),
        "component bodies must retain the normal rendered HTML subtree"
    );
    assert_eq!(out["diagnostics"].as_array().map(Vec::len), Some(0));
}

#[cfg(feature = "render")]
#[test]
fn render_html_without_frontmatter_yields_null_frontmatter() {
    let out = parse(zfb_md_wasm::render_html("# Just a heading\n", "{}"));
    assert_eq!(out["html"], "<h1>Just a heading</h1>");
    assert_eq!(out["frontmatter"], Value::Null);
}

#[cfg(feature = "render")]
#[test]
fn render_html_accepts_compile_tier_options_document() {
    // One options document must be shareable across both tiers:
    // `development` remains accepted (and ignored) here.
    let out = parse(zfb_md_wasm::render_html(
        "*hi*\n",
        r#"{"development":true}"#,
    ));
    assert_eq!(out["html"], "<p><em>hi</em></p>");
    assert_eq!(out["diagnostics"].as_array().map(Vec::len), Some(0));
}

#[cfg(feature = "render")]
#[test]
fn render_html_rejects_removed_jsx_runtime_option() {
    let out = parse(zfb_md_wasm::render_html(
        "# hi\n",
        r#"{"jsxRuntime":"react"}"#,
    ));
    assert_eq!(out["html"], Value::Null);
    assert_eq!(out["diagnostics"][0]["source"], "options");
    assert!(out["diagnostics"][0]["message"]
        .as_str()
        .unwrap()
        .contains("jsxRuntime"));
}

#[cfg(feature = "render")]
#[test]
fn render_html_infers_commonmark_for_md_and_keeps_mdx_for_mdx() {
    for options in [r#"{}"#, r#"{"filename":"preview.md"}"#] {
        let markdown = parse(zfb_md_wasm::render_html("Budget <8 ms\n", options));
        assert_eq!(markdown["html"], "<p>Budget &lt;8 ms</p>", "{options}");
        assert_eq!(
            markdown["diagnostics"].as_array().map(Vec::len),
            Some(0),
            "{options}"
        );
    }

    let mdx = parse(zfb_md_wasm::render_html(
        "Budget <8 ms\n",
        r#"{"filename":"preview.mdx"}"#,
    ));
    assert_eq!(mdx["html"], Value::Null);
    assert_eq!(mdx["diagnostics"][0]["source"], "markdown");
}

#[cfg(feature = "render")]
#[test]
fn render_html_explicit_dialect_overrides_extension_and_preserves_gfm() {
    let markdown = parse(zfb_md_wasm::render_html(
        "Budget <8 ms\n\n~~old~~\n",
        r#"{"filename":"preview.mdx","dialect":"markdown","pipeline":{"gfm":{"strikethrough":true}}}"#,
    ));
    assert_eq!(
        markdown["html"],
        "<p>Budget &lt;8 ms</p><p><del>old</del></p>"
    );
    assert_eq!(markdown["diagnostics"].as_array().map(Vec::len), Some(0));

    let mdx = parse(zfb_md_wasm::render_html(
        "Budget <8 ms\n",
        r#"{"filename":"preview.md","dialect":"mdx"}"#,
    ));
    assert_eq!(mdx["html"], Value::Null);
    assert_eq!(mdx["diagnostics"][0]["source"], "markdown");

    let no_strikethrough = parse(zfb_md_wasm::render_html(
        "~~old~~\n",
        r#"{"filename":"preview.md","pipeline":{"gfm":{"strikethrough":false}}}"#,
    ));
    assert_eq!(no_strikethrough["html"], "<p>~~old~~</p>");
}

#[cfg(feature = "compile")]
#[test]
fn compile_accepts_and_ignores_the_render_only_dialect() {
    let out = parse(zfb_md_wasm::compile(
        "<Widget />\n",
        r#"{"filename":"post.md","dialect":"markdown"}"#,
    ));
    assert!(out["code"]
        .as_str()
        .is_some_and(|code| code.contains("Widget")));
    assert_eq!(out["diagnostics"].as_array().map(Vec::len), Some(0));
}

#[cfg(feature = "render")]
#[test]
fn render_html_rejects_null_or_unknown_dialect_values() {
    for options in [r#"{"dialect":null}"#, r#"{"dialect":"commonmark"}"#] {
        let out = parse(zfb_md_wasm::render_html("# ok\n", options));
        assert_eq!(out["html"], Value::Null, "{options}");
        assert_eq!(out["diagnostics"][0]["source"], "options", "{options}");
    }
}

// ── options / frontmatter diagnostics ───────────────────────────────────────

#[cfg(feature = "render")]
#[test]
fn non_json_options_return_options_diagnostic() {
    let out = parse(zfb_md_wasm::render_html("# hi\n", "not json"));
    assert_eq!(out["html"], Value::Null);
    let diag = &out["diagnostics"][0];
    assert_eq!(diag["source"], "options");
    assert_eq!(diag["severity"], "error");
    // For `options` diagnostics line/column refer to the options JSON.
    assert_eq!(diag["line"], 1);
}

#[cfg(feature = "compile")]
#[test]
fn unknown_top_level_option_is_rejected() {
    let out = parse(zfb_md_wasm::compile("# hi\n", r#"{"bogus":1}"#));
    assert_eq!(out["code"], Value::Null);
    let diag = &out["diagnostics"][0];
    assert_eq!(diag["source"], "options");
    assert!(
        diag["message"]
            .as_str()
            .is_some_and(|m| m.contains("bogus")),
        "message must name the unknown field: {diag}"
    );
}

#[cfg(feature = "compile")]
#[test]
fn unknown_pipeline_option_is_rejected() {
    let out = parse(zfb_md_wasm::compile(
        "# hi\n",
        r#"{"pipeline":{"bogus":1}}"#,
    ));
    let diag = &out["diagnostics"][0];
    assert_eq!(diag["source"], "options");
    assert!(
        diag["message"]
            .as_str()
            .is_some_and(|m| m.contains("bogus")),
        "message must name the unknown field: {diag}"
    );
}

#[cfg(feature = "render")]
#[test]
fn unknown_theme_name_is_a_diagnostic_not_a_panic() {
    // Theme names are validated at pipeline construction (zfb#1067 /
    // zfb#1070); before zfb#1576 this path panicked through the facade's
    // `.expect` — on wasm32 that would trap and poison the instance.
    let out = parse(zfb_md_wasm::render_html(
        "# hi\n",
        r#"{"pipeline":{"theme":"NoSuchTheme"}}"#,
    ));
    assert_eq!(out["html"], Value::Null);
    let diag = &out["diagnostics"][0];
    assert_eq!(diag["source"], "options");
    assert!(
        diag["message"]
            .as_str()
            .is_some_and(|m| m.contains("NoSuchTheme")),
        "message must name the unknown theme: {diag}"
    );
}

#[cfg(feature = "render")]
#[test]
fn invalid_yaml_frontmatter_returns_frontmatter_diagnostic() {
    let out = parse(zfb_md_wasm::render_html(
        "---\ntitle: [oops\n---\nbody\n",
        "{}",
    ));
    assert_eq!(out["html"], Value::Null);
    assert_eq!(out["frontmatter"], Value::Null);
    let diag = &out["diagnostics"][0];
    assert_eq!(diag["source"], "frontmatter");
    assert!(
        diag["message"]
            .as_str()
            .is_some_and(|m| m.contains("invalid YAML")),
        "message must describe the YAML failure: {diag}"
    );
    // serde_yaml reports the interruption one line past the flow sequence
    // (YAML line 2) → +1 for the opening `---` = source line 3.
    assert_eq!(diag["line"], 3);
    assert_eq!(diag["column"], 1);
}

#[cfg(feature = "render")]
#[test]
fn unterminated_frontmatter_returns_frontmatter_diagnostic() {
    let out = parse(zfb_md_wasm::render_html(
        "---\ntitle: forever\nno closing\n",
        "{}",
    ));
    assert_eq!(out["html"], Value::Null);
    let diag = &out["diagnostics"][0];
    assert_eq!(diag["source"], "frontmatter");
    assert!(
        diag["message"]
            .as_str()
            .is_some_and(|m| m.contains("missing closing")),
        "message must describe the failure: {diag}"
    );
}

#[cfg(feature = "compile")]
#[test]
fn non_markdown_filename_is_an_options_diagnostic() {
    let out = parse(zfb_md_wasm::compile("# hi\n", r#"{"filename":"page.tsx"}"#));
    assert_eq!(out["code"], Value::Null);
    let diag = &out["diagnostics"][0];
    assert_eq!(diag["source"], "options");
    assert!(
        diag["message"]
            .as_str()
            .is_some_and(|m| m.contains(".md") && m.contains("page.tsx")),
        "message must name the offending filename and the accepted extensions: {diag}"
    );
}

// ── parseToAst tier ─────────────────────────────────────────────────────────
// The whole-tree position/UTF-16/custom-node proofs live in
// tests/parse_to_ast.rs; these cases cover the same diagnostics paths,
// closed-options document, and non-markdown-filename gate the compile/
// renderHtml tiers above are covered for, so parseToAst's cross-cutting
// behavior isn't only proven by its own dedicated file.

#[cfg(feature = "parse")]
#[test]
fn parse_to_ast_malformed_mdx_returns_structured_markdown_diagnostic() {
    // Same fixture/shift arithmetic as `compile_malformed_mdx_returns_structured_markdown_diagnostic`.
    let src = "---\ntitle: x\n---\n<Card>\n\nsome text\n";
    let out = parse(zfb_md_wasm::parse_to_ast(src, r#"{"filename":"bad.mdx"}"#));

    assert_eq!(out["ast"], Value::Null);
    assert_eq!(out["frontmatter"]["title"], "x");
    let diag = &out["diagnostics"][0];
    assert_eq!(diag["severity"], "error");
    assert_eq!(diag["source"], "markdown");
    assert!(
        diag["message"]
            .as_str()
            .is_some_and(|m| m.contains("closing tag")),
        "message must describe the failure: {diag}"
    );
    assert_eq!(diag["line"], 7);
    assert_eq!(diag["column"], 1);
}

#[cfg(feature = "parse")]
#[test]
fn parse_to_ast_non_json_options_return_options_diagnostic() {
    let out = parse(zfb_md_wasm::parse_to_ast("# hi\n", "not json"));
    assert_eq!(out["ast"], Value::Null);
    let diag = &out["diagnostics"][0];
    assert_eq!(diag["source"], "options");
    assert_eq!(diag["severity"], "error");
    assert_eq!(diag["line"], 1);
}

#[cfg(feature = "parse")]
#[test]
fn parse_to_ast_unknown_top_level_option_is_rejected() {
    let out = parse(zfb_md_wasm::parse_to_ast("# hi\n", r#"{"bogus":1}"#));
    assert_eq!(out["ast"], Value::Null);
    let diag = &out["diagnostics"][0];
    assert_eq!(diag["source"], "options");
    assert!(
        diag["message"]
            .as_str()
            .is_some_and(|m| m.contains("bogus")),
        "message must name the unknown field: {diag}"
    );
}

#[cfg(feature = "parse")]
#[test]
fn parse_to_ast_invalid_yaml_frontmatter_returns_frontmatter_diagnostic() {
    let out = parse(zfb_md_wasm::parse_to_ast(
        "---\ntitle: [oops\n---\nbody\n",
        "{}",
    ));
    assert_eq!(out["ast"], Value::Null);
    assert_eq!(out["frontmatter"], Value::Null);
    let diag = &out["diagnostics"][0];
    assert_eq!(diag["source"], "frontmatter");
    assert!(
        diag["message"]
            .as_str()
            .is_some_and(|m| m.contains("invalid YAML")),
        "message must describe the YAML failure: {diag}"
    );
}

#[cfg(feature = "parse")]
#[test]
fn parse_to_ast_non_markdown_filename_is_an_options_diagnostic() {
    let out = parse(zfb_md_wasm::parse_to_ast(
        "# hi\n",
        r#"{"filename":"page.tsx"}"#,
    ));
    assert_eq!(out["ast"], Value::Null);
    let diag = &out["diagnostics"][0];
    assert_eq!(diag["source"], "options");
    assert!(
        diag["message"]
            .as_str()
            .is_some_and(|m| m.contains(".md") && m.contains("page.tsx")),
        "message must name the offending filename and the accepted extensions: {diag}"
    );
}

#[cfg(feature = "parse")]
#[test]
fn parse_to_ast_rejects_compile_and_visitor_options() {
    for options in [
        r#"{"jsxRuntime":"react"}"#,
        r#"{"development":true}"#,
        r#"{"pipeline":{"theme":"InspiredGitHub"}}"#,
    ] {
        let out = parse(zfb_md_wasm::parse_to_ast("# hi\n", options));
        assert_eq!(out["ast"], Value::Null, "{options}");
        assert_eq!(out["diagnostics"].as_array().map(Vec::len), Some(1));
        assert_eq!(out["diagnostics"][0]["source"], "options", "{options}");
    }
}

// ── direct highlightCode tier ──────────────────────────────────────────────

#[cfg(feature = "highlight")]
#[test]
fn highlight_code_matches_the_native_semantic_renderer_for_promised_languages() {
    for (language, code) in [
        ("html", "<main data-x=\"a & b\">hello</main>"),
        ("css", ".button { color: red; }"),
        ("javascript", "const value = '<tag>';"),
    ] {
        let actual = parse(zfb_md_wasm::highlight_code(
            code,
            &format!(r#"{{"language":{language:?}}}"#),
        ));
        let expected = Highlighter::new()
            .render_class_highlight(code, language, "hi-", &BTreeMap::new())
            .expect("promised language is a valid native direct render")
            .html;

        assert_eq!(
            actual["html"], expected,
            "{language} must be byte-compatible"
        );
        assert_eq!(actual["diagnostics"], Value::Array(vec![]));
        assert!(
            actual["html"]
                .as_str()
                .is_some_and(|html| html.starts_with("<pre class=\"hi-root\"><code>")),
            "direct code must receive the class renderer wrapper, never Markdown fencing: {actual}"
        );
    }
}

#[cfg(feature = "highlight")]
#[test]
fn highlight_code_applies_prefix_and_full_name_role_overrides() {
    let out = parse(zfb_md_wasm::highlight_code(
        "const answer = 42;",
        r#"{"language":"javascript","classPrefix":"token-","roleClasses":{"keyword":"text-violet-600 dark:text-violet-400"}}"#,
    ));

    let html = out["html"].as_str().expect("valid direct highlight html");
    assert!(html.starts_with("<pre class=\"token-root\"><code>"));
    assert!(html.contains("class=\"text-violet-600 dark:text-violet-400\">const</span>"));
    assert!(
        !html.contains("token-kw"),
        "the canonical full-name role override must replace the default class: {html}"
    );
    assert_eq!(out["diagnostics"], Value::Array(vec![]));
}

#[cfg(feature = "highlight")]
#[test]
fn highlight_code_unknown_language_is_escaped_markup_plus_warning() {
    let out = parse(zfb_md_wasm::highlight_code(
        "<tag>&",
        r#"{"language":"not-a-bundled-syntax"}"#,
    ));

    assert_eq!(
        out["html"],
        r#"<pre class="hi-root"><code><span class="line">&lt;tag&gt;&amp;</span></code></pre>"#
    );
    let diagnostic = &out["diagnostics"][0];
    assert_eq!(diagnostic["severity"], "warning");
    assert_eq!(diagnostic["source"], "highlight");
    assert!(
        diagnostic["message"].as_str().is_some_and(|message| message
            .contains("not-a-bundled-syntax")
            && message.contains("fallback")),
        "warning must name the fallback language and behavior: {diagnostic}"
    );
    assert_eq!(diagnostic["line"], Value::Null);
    assert_eq!(diagnostic["column"], Value::Null);
}

#[cfg(feature = "highlight")]
#[test]
fn highlight_code_accepts_empty_and_incomplete_source() {
    let empty = parse(zfb_md_wasm::highlight_code("", r#"{"language":"rust"}"#));
    assert_eq!(empty["html"], r#"<pre class="hi-root"><code></code></pre>"#);
    assert_eq!(empty["diagnostics"], Value::Array(vec![]));

    let incomplete = parse(zfb_md_wasm::highlight_code(
        "const answer =",
        r#"{"language":"javascript"}"#,
    ));
    assert!(incomplete["html"].is_string());
    assert_eq!(incomplete["diagnostics"], Value::Array(vec![]));
}

#[cfg(feature = "highlight")]
#[test]
fn highlight_code_invalid_options_are_structured_and_non_trapping() {
    for options in [
        "not json",
        r#"{}"#,
        r#"{"language":""}"#,
        r#"{"language":"rust","mode":"inline"}"#,
        r#"{"language":"rust","classPrefix":"1hi-"}"#,
        r#"{"language":"rust","roleClasses":{"kw":"text-blue-600"}}"#,
        r#"{"language":"rust","unexpected":true}"#,
    ] {
        let out = parse(zfb_md_wasm::highlight_code("let value = 1;", options));
        assert_eq!(out["html"], Value::Null, "options {options:?}");
        let diagnostic = &out["diagnostics"][0];
        assert_eq!(diagnostic["severity"], "error", "options {options:?}");
        assert_eq!(diagnostic["source"], "options", "options {options:?}");
    }

    let malformed = parse(zfb_md_wasm::highlight_code("x", "not json"));
    assert_eq!(malformed["diagnostics"][0]["line"], 1);
    assert!(malformed["diagnostics"][0]["column"].is_u64());
}

// ── version ─────────────────────────────────────────────────────────────────

#[test]
fn version_falls_back_to_cargo_pkg_version_in_dev_builds() {
    // Release builds stamp the package semver with ZFB_RELEASE_VERSION at
    // compile time. Native crate tests intentionally run with that env unset,
    // so they verify the manifest fallback without spawning a heavy rebuild.
    assert_eq!(zfb_md_wasm::version(), env!("CARGO_PKG_VERSION"));
}

/// #5195: `pipeline.math` parses `$…$` / `$$…$$` with the site build's `$`
/// rule (`crates/zfb-md-ast/tests/fixtures/dollar-rule.json`) and writes the
/// site build's markup; without it the output is the 10.1.0 output.
#[cfg(feature = "render")]
#[test]
fn render_html_math_option_follows_the_dollar_rule() {
    let source = "Inline $a^2$ here.\n\n$$\nE=mc^2\n$$\n";
    let on = parse(zfb_md_wasm::render_html(
        source,
        r#"{"pipeline":{"math":true}}"#,
    ));
    assert_eq!(
        on["html"],
        "<p>Inline <code class=\"language-math math-inline\">a^2</code> here.</p>\
         <pre><code class=\"language-math math-display\">E=mc^2</code></pre>"
    );
    let off = parse(zfb_md_wasm::render_html(source, "{}"));
    assert_eq!(
        off["html"],
        "<p>Inline $a^2$ here.</p><p>$$\nE=mc^2\n$$</p>"
    );

    let table: Value = serde_json::from_str(include_str!(
        "../../zfb-md-ast/tests/fixtures/dollar-rule.json"
    ))
    .unwrap();
    for case in table["cases"].as_array().unwrap() {
        let input = case["input"].as_str().unwrap();
        for filename in ["a.md", "a.mdx"] {
            let options = format!(r#"{{"filename":"{filename}","pipeline":{{"math":true}}}}"#);
            let html = parse(zfb_md_wasm::render_html(input, &options))["html"]
                .as_str()
                .unwrap()
                .to_string();
            let expected = case["parts"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|p| p[0] == "math")
                .count();
            assert_eq!(
                html.matches("math-inline").count(),
                expected,
                "{filename} {input:?}: {html}"
            );
        }
    }
}
