//! Tests for `zfb_content::mdx_to_jsx_module`.
//!
//! Coverage:
//! 1. Each mdast node category in the sub-issue's coverage list emits a
//!    JSX shape that mentions the right tag/identifier.
//! 2. Error path: malformed MDX returns `PipelineError::Parse` with
//!    line/column info and never panics.
//! 3. Smoke test: emitter output is a valid TSX module accepted by
//!    SWC's TSX parser when the compiler capability is enabled.
//! 4. Real-world fixtures from zudo-doc round-trip through both stages.

use std::fs;
use std::path::PathBuf;

use zfb_content::frontmatter;
use zfb_content::pipeline::PipelineError;
use zfb_content::{mdx_to_jsx_module, MdxJsxOptions};

#[cfg(feature = "compiler")]
#[path = "support/swc_parse.rs"]
mod swc_parse;
#[cfg(feature = "compiler")]
use swc_parse::{CompileOptions, SwcPipeline};

#[path = "support/table_tags.rs"]
mod table_tags;
use table_tags::{assert_no_structure_paragraph, table_tag_sequence};

fn emit(src: &str) -> String {
    mdx_to_jsx_module(src, MdxJsxOptions::default()).expect("emit ok")
}

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("mdx-real")
}

// ───────────────────────────────────────────────────────────────────
// Per-node coverage tests
// ───────────────────────────────────────────────────────────────────

#[test]
fn module_skeleton_is_present() {
    let out = emit("hello");
    // The two pieces every module must have.
    assert!(out.contains("function _createMdxContent("));
    assert!(out.contains("export default function MDXContent(props = {})"));
    // The default `_components` map and the spread of overrides.
    assert!(out.contains("const _components = {"));
    assert!(out.contains("...components,"));
    // Always wraps the body in the owned Fragment.
    assert!(out.contains(
        "import { Fragment as _Fragment } from \"@takazudo/zfb/zudo-react/jsx-runtime\""
    ));
    assert!(out.contains("<_Fragment>"));
    assert!(out.contains("</_Fragment>"));
}

#[test]
fn headings_h1_through_h6_emit_components() {
    for depth in 1..=6 {
        let src = format!("{} h{}\n", "#".repeat(depth), depth);
        let out = emit(&src);
        let tag = format!("h{depth}");
        assert!(
            out.contains(&format!("{tag}: \"{tag}\",")),
            "depth {depth}: missing default-tag entry; got:\n{out}"
        );
        assert!(
            out.contains(&format!("<_components.{tag}>")),
            "depth {depth}: missing open tag; got:\n{out}"
        );
        assert!(
            out.contains(&format!("</_components.{tag}>")),
            "depth {depth}: missing close tag; got:\n{out}"
        );
    }
}

#[test]
fn paragraph_emits_p_with_text() {
    let out = emit("hello world");
    assert!(out.contains("<_components.p>{\"hello world\"}</_components.p>"));
}

#[test]
fn emphasis_strong_inline_code() {
    let out = emit("a *em* b **strong** c `code` d");
    assert!(out.contains("<_components.em>"));
    assert!(out.contains("<_components.strong>"));
    assert!(out.contains("<_components.code>{\"code\"}</_components.code>"));
}

#[test]
fn fenced_code_preserves_lang_and_meta() {
    let out = emit("```rust title=\"main.rs\"\nfn main() {}\n```\n");
    assert!(out.contains("<_components.pre>"));
    assert!(out.contains("<_components.code"));
    assert!(out.contains("class=\"language-rust\""));
    assert!(out.contains("data-lang=\"rust\""));
    // `meta` is preserved — including embedded quote escapes.
    assert!(
        out.contains("data-meta=\"title=&quot;main.rs&quot;\""),
        "meta attr missing or unescaped:\n{out}"
    );
    // The body is in a JS string literal, so the source is escaped.
    assert!(out.contains("\"fn main() {}\""));
}

#[test]
fn generated_code_and_math_classes_use_owned_jsx_props() {
    let out = emit(
        "```rust\nfn main() {}\n```\n\n$$\nx^2\n$$\n\nInline $y^2$.\n\n<div className=\"authored\" />\n",
    );

    for expected in [
        "<_components.code class=\"language-rust\" data-lang=\"rust\">",
        "<_components.code class=\"language-math math-display\">",
        "<_components.code class=\"language-math math-inline\">",
        "<_components.div className=\"authored\" />",
    ] {
        assert!(out.contains(expected), "missing {expected}:\n{out}");
    }
    assert!(
        !out.contains("className=\"language-"),
        "generated React-spelled class prop leaked into owned JSX:\n{out}"
    );
}

#[test]
fn link_with_and_without_title() {
    let out = emit("[a](https://example.com)");
    assert!(out.contains("<_components.a href=\"https://example.com\">{\"a\"}</_components.a>"));

    let out = emit("[a](https://example.com \"hi\")");
    assert!(out.contains("href=\"https://example.com\""));
    assert!(out.contains("title=\"hi\""));
}

#[test]
fn image_self_closes_with_attrs() {
    let out = emit("![alt text](pic.png)");
    assert!(out.contains("<_components.img src=\"pic.png\" alt=\"alt text\" />"));

    let out = emit("![alt](pic.png \"caption\")");
    assert!(out.contains("title=\"caption\""));
}

#[test]
fn ordered_and_unordered_lists() {
    let out = emit("- a\n- b\n");
    assert!(out.contains("<_components.ul>"));
    assert!(out.contains("<_components.li>"));

    let out = emit("1. one\n2. two\n");
    assert!(out.contains("<_components.ol>"));

    // Custom start.
    let out = emit("3. three\n4. four\n");
    assert!(
        out.contains("start={3}"),
        "expected start={{3}} attr in:\n{out}"
    );
}

#[test]
fn blockquote_wraps_children() {
    let out = emit("> hi\n");
    assert!(out.contains("<_components.blockquote>"));
}

#[test]
fn thematic_break_and_break_are_void() {
    let out = emit("---\n");
    assert!(out.contains("<_components.hr />"));
    // A trailing two spaces produces a hard break inside a paragraph.
    let out = emit("a  \nb\n");
    assert!(out.contains("<_components.br />"));
}

#[test]
fn delete_strikethrough_via_synthetic_node() {
    // Two ways a `<del>` element can reach the emitter:
    //
    // 1. Author-written `<del>` MDX-JSX element — covered here. The
    //    lowercase JSX-element path routes through `_components.del`
    //    regardless of the GFM strikethrough flag.
    let out = emit("text with <del>gone</del> here");
    assert!(out.contains("<_components.del>"));
    assert!(out.contains("</_components.del>"));
}

#[test]
fn gfm_strikethrough_parses_with_conservative_default() {
    // 2. GFM `~~text~~` shorthand — under the conservative default
    //    (`markdown.gfm` omitted from `zfb.config.ts`), strikethrough
    //    is ON, so `~~gone~~` parses into a `Delete` mdast node and
    //    the emitter routes it through `_components.del`. Sub-issue #61
    //    of zudo-design-token-panel #60.
    let out = emit("text with ~~gone~~ here");
    assert!(
        out.contains("<_components.del>"),
        "expected <_components.del> in:\n{out}"
    );
    assert!(out.contains("</_components.del>"));
}

#[test]
fn html_literal_path_is_exercised_by_unit_tests() {
    // Under MDX parse options, raw HTML is disabled in favour of JSX
    // (HTML comments are even a parse error — markdown-rs suggests
    // `{/* text */}` instead). So `MdastNode::Html` never appears
    // through the public `mdx_to_jsx_module(str)` entry point.
    //
    // The rawHtml emission path is covered by the
    // in-crate unit test `html_node_emits_dangerously_set_inner_html`
    // in `src/mdx_jsx_emit.rs`, which feeds a synthetic `Html` node
    // straight into the emitter. This test documents the rationale
    // here so future readers don't try to add a string-input case
    // that markdown-rs will reject.
    let res = mdx_to_jsx_module("<!-- a -->\n", MdxJsxOptions::default());
    assert!(
        res.is_err(),
        "MDX rejects HTML comments — keep this assertion as the contract pin"
    );
}

#[test]
fn mdx_jsx_pascal_case_components_require_prop() {
    let out = emit("<Note title=\"hi\">body</Note>\n");
    // Pascal-case identifier preamble.
    assert!(out.contains("const Note = _components.Note ?? components.Note;"));
    assert!(out.contains(
        "if (!Note) throw new Error(\"MDX requires `Note` to be passed via the `components` prop\");",
    ));
    // Used in body with original attrs.
    assert!(out.contains("<Note title=\"hi\">"));
    assert!(out.contains("</Note>"));
}

#[test]
fn mdx_jsx_self_closing() {
    let out = emit("<Hr />\n");
    assert!(out.contains("const Hr = _components.Hr"));
    assert!(out.contains("<Hr />"));
}

#[test]
fn mdx_jsx_lowercase_routes_through_components() {
    // Lowercase MDX JSX (e.g. <span>) goes through _components.span,
    // matching the override-anything contract of the canonical shape.
    let out = emit("<span class=\"x\">hi</span>\n");
    assert!(out.contains("<_components.span class=\"x\">"));
    assert!(out.contains("</_components.span>"));
}

#[test]
fn mdx_attr_expression_survives_verbatim() {
    let out = emit("<Note count={1 + 2}>x</Note>\n");
    assert!(out.contains("count={1 + 2}"));
}

#[test]
fn mdx_spread_attribute_preserved() {
    let out = emit("<Note {...rest}>x</Note>\n");
    assert!(
        out.contains("{...rest}"),
        "expected spread attr verbatim:\n{out}"
    );
}

#[test]
fn mdx_invalid_spread_attribute_is_dropped_and_module_stays_parseable() {
    // The exact #2220/#2241 field shape: a backslash-escape leaking
    // outside a string in a spread attribute. Pre-#2241 this reached the
    // compiled module unescaped and tripped the bundler's SWC parse gate
    // (`jsx_module_parse_failure` in `crates/zfb-build/src/bundler.rs`),
    // degrading the whole page to the `<pre data-zfb-content-fallback>`
    // shape. No-pipeline path: attribute still dropped, but there is no
    // diagnostic channel here (see `mdx_to_jsx_module`'s doc comment).
    let out = emit("<a {...\\bad}>link</a>\n");
    assert!(
        !out.contains(r"\bad"),
        "the invalid spread's bytes must not reach the compiled module: {out}"
    );
    // The element itself, and its children, must still be present — only
    // the one bad attribute is omitted.
    assert!(
        out.contains("link"),
        "surrounding content must survive: {out}"
    );
    #[cfg(feature = "compiler")]
    {
        let pipeline = SwcPipeline::new();
        let opts = CompileOptions::default().with_filename("t.tsx");
        pipeline.compile(&out, &opts).unwrap_or_else(|e| {
            panic!("dropping the invalid spread must leave a parseable module: {e}\n{out}")
        });
    }
}

#[test]
fn mdx_invalid_spread_attribute_warns_through_the_pipeline_path() {
    use zfb_content::pipeline::Pipeline;

    let mut pipeline = Pipeline::with_defaults();
    pipeline.reset_per_entry();
    let out = zfb_content::mdx_to_jsx_module_with_pipeline(
        "<a {...\\bad}>link</a>\n",
        MdxJsxOptions::default(),
        &mut pipeline,
    )
    .expect("compile ok");

    assert!(
        !out.contains(r"\bad"),
        "the invalid spread's bytes must not reach the compiled module: {out}"
    );
    #[cfg(feature = "compiler")]
    {
        let compiled = SwcPipeline::new()
            .compile(&out, &CompileOptions::default().with_filename("t.tsx"))
            .unwrap_or_else(|e| {
                panic!("dropping the invalid spread must leave a parseable module: {e}\n{out}")
            });
        assert!(!compiled.code.is_empty());
    }

    let diags = pipeline.take_markdown_diagnostics();
    assert_eq!(
        diags.len(),
        1,
        "expected exactly 1 diagnostic, got {diags:?}"
    );
    match &diags[0] {
        zfb_md_ast::diagnostics::MarkdownDiagnostic::Generic {
            severity, message, ..
        } => {
            assert_eq!(
                *severity,
                zfb_md_ast::diagnostics::DiagnosticSeverity::Warning
            );
            assert!(
                message.contains(r"...\bad"),
                "diagnostic must name the offending spread value: {message}"
            );
            assert!(
                message.contains("byte "),
                "diagnostic must include the underlying SWC parse error/position, not just \
                 \"is not valid JS\": {message}"
            );
        }
        other => panic!("expected a Generic diagnostic, got {other:?}"),
    }
}

#[test]
fn mdx_text_expression_passes_through() {
    let out = emit("hello {1 + 1} world\n");
    // `{1 + 1}` should be visible verbatim in the output.
    assert!(
        out.contains("{1 + 1}"),
        "expected text expression verbatim:\n{out}"
    );
}

#[test]
fn mdx_flow_expression_passes_through() {
    // A flow expression sits at block level (its own line, no
    // surrounding paragraph).
    let out = emit("{1 + 1}\n");
    assert!(out.contains("{1 + 1}"));
}

#[test]
fn text_escapes_quotes_and_backslashes() {
    let out = emit(r#"a "b" \ c"#);
    // Inside the JS string literal: " → \", \ → \\
    assert!(out.contains(r#""a \"b\" \\ c""#));
}

#[test]
fn default_components_are_alphabetised_and_unique() {
    // Use a repeated tag (p) to make sure we don't emit duplicates.
    let out = emit("# H1\n\npara\n\npara2\n\n## H2\n");
    let body_start = out.find("const _components = {").unwrap();
    let body_end = out[body_start..].find("...components,").unwrap();
    let block = &out[body_start..body_start + body_end];

    let lines: Vec<&str> = block.lines().filter(|l| l.contains(": \"")).collect();
    let names: Vec<&str> = lines
        .iter()
        .map(|l| l.trim().split(':').next().unwrap())
        .collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted, "tags must be alphabetised in:\n{block}");
    // No duplicates.
    let mut dedup = sorted.clone();
    dedup.dedup();
    assert_eq!(sorted, dedup, "tags must be unique in:\n{block}");
}

// ───────────────────────────────────────────────────────────────────
// ESM import stripping (B-14-5 regression tests)
//
// markdown-rs requires `mdx_esm_parse` to be Some for the MdxjsEsm
// construct to activate. Without it, import statements fall through
// to Paragraph parsing: `import { Foo } from "pkg"` becomes a
// paragraph where `{ Foo }` is an MdxTextExpression that evaluates to
// the `Foo` identifier (undefined at runtime → empty string in the
// rendered output, leaving the double-space skeleton visible).
// ───────────────────────────────────────────────────────────────────

/// Default import (`import X from 'pkg'`) must be stripped from output
/// and must not appear inside the rendered JSX body.
#[test]
fn esm_default_import_is_stripped() {
    let out = emit("import PresetGenerator from '@/components/preset-generator';\n\nhello\n");
    // The import keyword and module specifier must NOT leak into the body.
    assert!(
        !out.contains("import PresetGenerator"),
        "default import leaked into JSX output:\n{out}"
    );
    assert!(
        !out.contains("components/preset-generator"),
        "module path leaked into JSX output:\n{out}"
    );
    // The rest of the document still renders.
    assert!(out.contains("\"hello\""), "body text missing:\n{out}");
}

/// Named import (`import { X } from 'pkg'`) must be stripped, not rendered
/// as a paragraph. Before the fix, `{ X }` was parsed as an MdxTextExpression
/// inside a Paragraph, producing `import  from "pkg"` (double-space) in the
/// rendered output.
#[test]
fn esm_named_import_is_stripped() {
    let out = emit("import { Island } from \"@takazudo/zfb\";\n\nhello\n");
    // The source import must not appear in the JSX body. Check for the
    // exact authored specifier (the owned runtime import has a longer subpath).
    assert!(
        !out.contains("from \"@takazudo/zfb\""),
        "module specifier leaked into JSX output:\n{out}"
    );
    // The "import " text (with trailing space as it appears in the source
    // paragraph form) must not appear in the rendered body.
    assert!(
        !out.contains("\"import "),
        "import text leaked as JS string literal:\n{out}"
    );
    // Body still renders.
    assert!(out.contains("\"hello\""), "body text missing:\n{out}");
}

/// Two consecutive imports (default then named) must both be stripped.
/// This is the exact pattern from /docs/getting-started/setup-preset-generator.
#[test]
fn esm_two_consecutive_imports_are_stripped() {
    let src = "import PresetGenerator from '@/components/preset-generator';\nimport { Island } from \"@takazudo/zfb\";\n\nhello\n";
    let out = emit(src);
    // Neither module specifier must appear in the output body.
    assert!(
        !out.contains("preset-generator"),
        "preset-generator module path leaked:\n{out}"
    );
    assert!(
        !out.contains("from \"@takazudo/zfb\""),
        "@takazudo/zfb module specifier leaked:\n{out}"
    );
    // The import text must not appear as a JS string literal (which would
    // indicate it was emitted inside a paragraph).
    assert!(
        !out.contains("\"import "),
        "import text leaked as JS string literal:\n{out}"
    );
    // Body still renders.
    assert!(out.contains("\"hello\""), "body text missing:\n{out}");
}

/// ESM export statements must also be stripped (export const, export default, etc.).
#[test]
fn esm_export_statement_is_stripped() {
    let out = emit("export const version = '1.0.0';\n\nhello\n");
    assert!(
        !out.contains("export const version"),
        "export statement leaked:\n{out}"
    );
    assert!(out.contains("\"hello\""), "body text missing:\n{out}");
}

// ───────────────────────────────────────────────────────────────────
// Error-path tests
// ───────────────────────────────────────────────────────────────────

#[test]
fn unterminated_jsx_returns_parse_error_not_panic() {
    // An MDX flow JSX element with an unterminated expression
    // attribute is the canonical "unrecoverable parse" case for
    // markdown-rs.
    let res = mdx_to_jsx_module(
        "<Note attr={\n",
        MdxJsxOptions::default().with_filename("bad.mdx"),
    );
    let err = res.expect_err("expected parse error");
    let PipelineError::Parse(msg) = err;
    // Filename surfaces.
    assert!(msg.contains("bad.mdx"), "filename missing in: {msg}");
    // markdown-rs's Display includes the line:col-line:col span up
    // front, so we expect a digit somewhere in the message.
    assert!(
        msg.chars().any(|c| c.is_ascii_digit()),
        "expected line/column info in: {msg}"
    );
}

/// R3 (#5215): an unclosed tag above `---`/`===` used to panic inside
/// markdown-rs ("expected heading on stack"); it is a parse error naming the
/// file and the underline's line, like the same mistake without the underline.
#[test]
fn unclosed_tag_above_setext_underline_returns_parse_error_not_panic() {
    for (src, line) in [
        ("text <b>bold\n---\n\nnext\n", 2),
        ("Hello <b>bold\n===\n", 2),
        ("intro\n\n<Note>Some text\n---\n", 4),
    ] {
        let err = mdx_to_jsx_module(src, MdxJsxOptions::default().with_filename("draft.mdx"))
            .expect_err("expected parse error");
        let PipelineError::Parse(msg) = err;
        assert!(
            msg.starts_with(&format!("draft.mdx: {line}:")),
            "{src:?}: {msg}"
        );
        assert!(msg.contains("unclosed tag"), "{src:?}: {msg}");
    }
}

#[test]
fn unbalanced_brace_expression_returns_parse_error() {
    // `{` without matching `}` is invalid MDX.
    let res = mdx_to_jsx_module("text {unbalanced\n", MdxJsxOptions::default());
    let err = res.expect_err("expected parse error");
    let PipelineError::Parse(msg) = err;
    assert!(!msg.is_empty(), "error message must not be empty");
}

// ───────────────────────────────────────────────────────────────────
// Smoke test — emitter output compiles via SWC
// ───────────────────────────────────────────────────────────────────

/// Parse `jsx_module` through SWC's TSX parser and assert the accepted
/// source contains the canonical `MDXContent` export.
#[cfg(feature = "compiler")]
fn assert_swc_accepts(jsx_module: &str, label: &str) {
    let pipeline = SwcPipeline::new();
    let opts = CompileOptions::default().with_filename(format!("{label}.tsx"));
    let compiled = pipeline.compile(jsx_module, &opts).unwrap_or_else(|e| {
        panic!("SWC rejected emitter output for {label}: {e}\n--- src ---\n{jsx_module}")
    });
    assert!(
        !compiled.code.is_empty(),
        "SWC produced empty code for {label}"
    );
    // The default export is present in the parser-accepted source.
    assert!(
        compiled.code.contains("MDXContent"),
        "compiled output missing MDXContent for {label}:\n{}",
        compiled.code
    );
}

#[test]
#[cfg(feature = "compiler")]
fn smoke_simple_markdown_compiles_via_swc() {
    let jsx = emit("# Hello\n\nFoo *bar* baz.\n");
    assert_swc_accepts(&jsx, "simple");
}

#[test]
#[cfg(feature = "compiler")]
fn smoke_with_jsx_components_compiles_via_swc() {
    let jsx = emit("# Hello\n\n<Note title=\"hi\">body</Note>\n");
    assert_swc_accepts(&jsx, "with-jsx");
}

#[test]
#[cfg(feature = "compiler")]
fn smoke_self_closing_jsx_compiles_via_swc() {
    let jsx = emit("<Hr />\n\nafter\n");
    assert_swc_accepts(&jsx, "self-closing");
}

/// remark-math `$$...$$` and `$...$` flow through the emitter cleanly
/// — historically (zfb#93) LaTeX content leaked into the JSX as bare
/// `{\foo}` expression containers and SWC/esbuild rejected the
/// resulting module. This smoke test guards that regression by
/// piping a real-world-flavoured math fixture through the full
/// emitter → SWC pipeline.
#[test]
#[cfg(feature = "compiler")]
fn smoke_math_block_and_inline_compile_via_swc() {
    let src = "## Limit\n\nWhen $x \\to \\infty$ the integral converges:\n\n$$\n\\int_{-\\infty}^{\\infty} f(x)\\,dx\n$$\n";
    let jsx = emit(src);
    assert_swc_accepts(&jsx, "remark-math");
}

// ───────────────────────────────────────────────────────────────────
// Real-world fixtures from zudo-doc
// ───────────────────────────────────────────────────────────────────

fn fixture_files() -> Vec<PathBuf> {
    let dir = fixture_dir();
    let mut out: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("read fixture dir {dir:?}: {e}"))
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "mdx"))
        .collect();
    // Stable order across platforms.
    out.sort();
    assert!(
        out.len() >= 2,
        "expected at least 2 real-world MDX fixtures in {dir:?}, found {}",
        out.len()
    );
    out
}

#[test]
fn real_world_fixtures_round_trip_through_emitter() {
    for path in fixture_files() {
        let raw = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path:?}: {e}"));
        // Strip frontmatter — the emitter expects body-only input.
        let uf = frontmatter::extract(&path, &raw)
            .unwrap_or_else(|e| panic!("frontmatter parse {path:?}: {e}"));
        let body = uf
            .body
            .unwrap_or_else(|| panic!("md/mdx fixture must have a body: {path:?}"));
        let label = path.file_name().unwrap().to_string_lossy().into_owned();
        let jsx = mdx_to_jsx_module(&body, MdxJsxOptions::default().with_filename(label.clone()))
            .unwrap_or_else(|e| panic!("emit {label}: {e}"));
        assert!(
            jsx.contains("export default function MDXContent"),
            "{label}: missing default export"
        );
        // Each fixture should also pass the SWC smoke test.
        #[cfg(feature = "compiler")]
        assert_swc_accepts(&jsx, &label);
    }
}

// ───────────────────────────────────────────────────────────────────
// C1 — Composed emit invariants: lowercase-degrade + PascalCase-throw
// in the same MDX document.
//
// The two invariants from issue #617:
//   a. An unmapped lowercase tag degrades to the native HTML element.
//      The emitter pre-seeds `_components.span = "span"` so a caller
//      that passes no `span` override gets the intrinsic tag back.
//   b. A missing PascalCase component hard-throws.
//      The emitter emits `if (!Note) throw new Error(...)` for every
//      PascalCase identifier referenced in the MDX source.
//
// Both paths coexist in a single emitted function — this test proves
// they compose correctly and that neither path interferes with the other.
// ───────────────────────────────────────────────────────────────────

#[test]
fn c1_lowercase_degrade_and_pascal_throw_compose_in_same_document() {
    // A document with BOTH a lowercase MDX JSX element (<span>) and a
    // PascalCase component (<Note>). The emitter must handle both paths
    // in a single _createMdxContent function.
    let out = emit("A <span>low</span> and a <Note>high</Note>.\n");

    // Invariant (a) — lowercase `span` degrades to the intrinsic tag.
    // The emitter pre-seeds `_components.span = "span"` so that when no
    // `components.span` override is supplied, the browser renders a native
    // <span> element. The emitted form routes through `_components.span`.
    assert!(
        out.contains("span: \"span\","),
        "lowercase span must be pre-seeded as the intrinsic tag; got:\n{out}"
    );
    assert!(
        out.contains("<_components.span>"),
        "span element must route through _components.span; got:\n{out}"
    );
    assert!(
        out.contains("</_components.span>"),
        "span close tag must use _components.span; got:\n{out}"
    );

    // Invariant (b) — PascalCase `Note` hard-throws when missing.
    // The emitter emits a guard that throws if `_components.Note` and
    // `components.Note` are both falsy. This is the "missing PascalCase
    // component still hard-throws" invariant from #617.
    assert!(
        out.contains("const Note = _components.Note ?? components.Note;"),
        "PascalCase Note must be resolved via _components/components; got:\n{out}"
    );
    assert!(
        out.contains(
            "if (!Note) throw new Error(\"MDX requires `Note` to be passed via the `components` prop\");"
        ),
        "PascalCase Note must emit a hard-throw guard; got:\n{out}"
    );
    assert!(
        out.contains("<Note>"),
        "Note element must be rendered; got:\n{out}"
    );

    // Both paths exist in the same function body — neither suppresses the other.
    let span_idx = out
        .find("span: \"span\",")
        .expect("span pre-seed must be present");
    let note_throw_idx = out
        .find("if (!Note) throw")
        .expect("Note throw guard must be present");
    // The _components initialization (with span pre-seed) must appear before
    // the PascalCase guard (which runs after _components is built).
    assert!(
        span_idx < note_throw_idx,
        "span pre-seed (idx {span_idx}) must precede Note throw guard (idx {note_throw_idx})"
    );
}

// ───────────────────────────────────────────────────────────────────
// Explicit MDX tables (zfb#4232) — direct (no-pipeline) route
// ───────────────────────────────────────────────────────────────────

const TABLE_REPRO: &str =
    "<table>\n<thead><tr><th>A</th></tr></thead>\n<tbody>\n<tr><td>B</td></tr>\n</tbody>\n</table>\n";

#[test]
fn explicit_table_sections_emit_without_paragraph_wrappers() {
    let out = emit(TABLE_REPRO);
    assert_eq!(
        table_tag_sequence(&out),
        ["table", "thead", "tr", "th", "tbody", "tr", "td"],
        "{out}"
    );
    for tag in ["table", "thead", "tbody", "tr", "th", "td"] {
        let needle = format!("{tag}: \"{tag}\",");
        assert!(out.contains(&needle), "missing `{needle}`:\n{out}");
    }
    #[cfg(feature = "compiler")]
    assert_swc_accepts(&out, "explicit-table");
}

#[test]
fn explicit_table_exploded_row_emits_without_paragraph_wrappers() {
    let out = emit("<table>\n<tbody>\n<tr>\n<td>B</td>\n</tr>\n</tbody>\n</table>\n");
    assert_eq!(
        table_tag_sequence(&out),
        ["table", "tbody", "tr", "td"],
        "{out}"
    );
}

#[test]
fn explicit_table_blank_lines_and_multiple_rows_emit_without_paragraph_wrappers() {
    let out = emit(
        "<table>\n\n<thead><tr><th>A</th><th>B</th></tr></thead>\n\n<tbody>\n<tr><td>1</td><td>2</td></tr>\n<tr><td>3</td><td>4</td></tr>\n</tbody>\n\n</table>\n",
    );
    assert_eq!(
        table_tag_sequence(&out),
        ["table", "thead", "tr", "th", "th", "tbody", "tr", "td", "td", "tr", "td", "td"],
        "{out}"
    );
}

#[test]
fn explicit_table_caption_colgroup_and_tfoot_emit_without_paragraph_wrappers() {
    let out = emit(
        "<table>\n<caption>Totals</caption>\n<colgroup><col /></colgroup>\n<tbody>\n<tr><td>1</td></tr>\n</tbody>\n<tfoot><tr><td>Sum</td></tr></tfoot>\n</table>\n",
    );
    assert_eq!(
        table_tag_sequence(&out),
        ["table", "caption", "colgroup", "col", "tbody", "tr", "td", "tfoot", "tr", "td"],
        "{out}"
    );
}

#[test]
fn explicit_table_cell_content_keeps_its_paragraph_and_component() {
    let out = emit(
        "<table>\n<tbody>\n<tr>\n<td>\n\nCell prose.\n\n</td>\n<td><Badge>x</Badge></td>\n</tr>\n</tbody>\n</table>\n",
    );
    let seq = table_tag_sequence(&out);
    assert_no_structure_paragraph(&seq, &out);
    let paragraphs: Vec<_> = seq
        .iter()
        .enumerate()
        .filter(|(_, tag)| *tag == "p")
        .map(|(i, _)| i)
        .collect();
    assert_eq!(paragraphs.len(), 1, "{seq:?}\n{out}");
    assert_eq!(seq[paragraphs[0] - 1], "td", "{seq:?}\n{out}");
    assert!(out.contains("Cell prose."), "{out}");
    assert!(out.contains("<Badge>"), "{out}");
}

#[test]
fn explicit_table_leaves_surrounding_paragraphs_alone() {
    let out =
        emit("Before.\n\n<table>\n<tbody>\n<tr><td>B</td></tr>\n</tbody>\n</table>\n\nAfter.\n");
    assert_eq!(
        table_tag_sequence(&out),
        ["table", "tbody", "tr", "td"],
        "{out}"
    );
    assert_eq!(out.matches("<_components.p>").count(), 2, "{out}");
}

#[test]
fn pascal_case_table_component_keeps_its_paragraph() {
    let out = emit("<Table>\n<tr><td>A</td></tr>\n</Table>\n");
    assert!(
        out.contains("<Table><_components.p><_components.tr>"),
        "a component parent must not be normalised:\n{out}"
    );
}

#[test]
fn expression_wrapped_table_is_unchanged() {
    let out = emit(
        "{<table>\n<thead><tr><th>A</th></tr></thead>\n<tbody>\n<tr><td>B</td></tr>\n</tbody>\n</table>}\n",
    );
    assert!(
        out.contains("<thead><tr><th>A</th></tr></thead>"),
        "expression body must stay verbatim:\n{out}"
    );
    assert!(!out.contains("<_components.thead"), "{out}");
}

/// A parse error inside a cell still names the cell's own line: the
/// normalisation runs after the parse and moves nodes without rewriting
/// their positions (pinned at the mdast level by
/// `zfb_md_ast::table_paragraph`'s `spliced_children_keep_their_positions`).
#[test]
fn explicit_table_cell_error_reports_the_cell_line() {
    let err = mdx_to_jsx_module(
        "<table>\n<tbody>\n<tr><td>B</tr>\n</tbody>\n</table>\n",
        MdxJsxOptions::default().with_filename("cell.mdx"),
    )
    .expect_err("mismatched closing tag must fail to parse");
    let PipelineError::Parse(msg) = err;
    assert!(msg.contains("cell.mdx"), "filename missing in: {msg}");
    assert!(msg.contains("3:"), "expected the cell's line (3) in: {msg}");
}

// Compact intrinsic tables must be lifted out of the paragraph produced by
// markdown-rs, on both MDX compilation routes (zfb#4254).
#[test]
fn compact_table_emits_without_an_enclosing_paragraph() {
    let out =
        emit("<table><thead><tr><th>A</th></tr></thead><tbody><tr><td>B</td></tr></tbody></table>");
    assert!(!out.contains("<_components.p>"), "{out}");
    assert_eq!(
        table_tag_sequence(&out),
        ["table", "thead", "tr", "th", "tbody", "tr", "td"],
        "{out}"
    );
    for tag in ["table", "thead", "tbody", "tr", "th", "td"] {
        assert!(out.contains(&format!("{tag}: \"{tag}\",")), "{out}");
    }
    #[cfg(feature = "compiler")]
    assert_swc_accepts(&out, "compact-table.tsx");
}

#[test]
fn compact_table_preserves_adjacent_markdown_and_inline_jsx() {
    let out = emit(
        "Before **bold** <span>inline</span>.\n<table className=\"compact\"><tbody><tr><td>B</td></tr></tbody></table>\nAfter <Badge>x</Badge>.",
    );
    assert_eq!(out.matches("<_components.p>").count(), 2, "{out}");
    let table_start = out.find("<_components.table").expect("table opens");
    let table_end =
        out.find("</_components.table>").expect("table closes") + "</_components.table>".len();
    assert!(
        out[..table_start].trim_end().ends_with("</_components.p>"),
        "{out}"
    );
    assert!(
        out[table_end..].trim_start().starts_with("<_components.p>"),
        "{out}"
    );
    assert!(out.contains("<_components.strong>"), "{out}");
    assert!(out.contains("<_components.span>"), "{out}");
    assert!(out.contains("<Badge>"), "{out}");
    assert!(out.contains("className=\"compact\""), "{out}");
}
