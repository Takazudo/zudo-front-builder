//! zfb#5123: Markdown diagnostics report FILE line numbers, not lines
//! relative to the body left after frontmatter removal.
//!
//! Every real compile site strips the frontmatter and hands only the body
//! to the MDX emitter, so markdown-rs positions start at the body's first
//! line. Before the fix a 7-line frontmatter turned file line 11 into
//! line 4 in both the parse error and the ZB012 directive warning.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use zfb_content::frontmatter::extract_markdown;
use zfb_content::mdx_jsx_emit::{
    compile_mdx_to_jsx_module_cached, compile_mdx_to_jsx_module_cached_with_deps,
    mdx_to_jsx_module_with_pipeline, MdxJsxOptions, MdxModuleCache,
};
use zfb_content::pipeline::Pipeline;
use zfb_md_ast::diagnostics::MarkdownDiagnostic;
use zfb_md_ast::{DirectiveSpec, MarkdownFeaturesConfig};

/// 7 frontmatter lines (`---` … `---`), a blank line, then the body:
/// file line 9 is the body's first line.
const FRONTMATTER: &str = "---\ntitle: T\na: 1\nb: 2\nc: 3\nd: 4\n---\n\n";

fn pipeline(root: &Path) -> Pipeline {
    let mut directives = HashMap::new();
    directives.insert("note".to_string(), DirectiveSpec::Short("Note".into()));
    let features = MarkdownFeaturesConfig {
        directives: Some(directives),
        ..Default::default()
    };
    let mut p = Pipeline::with_defaults_and_features(&features);
    p.set_build_context_roots(root.to_path_buf(), root.join("public"));
    p
}

/// Write `FRONTMATTER + body_lines` to `content/a.mdx`, returning the path
/// and the body exactly as the frontmatter extractor yields it.
fn write_doc(root: &Path, body: &str) -> (std::path::PathBuf, String) {
    let dir = root.join("content");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.mdx");
    let source = format!("{FRONTMATTER}{body}");
    fs::write(&path, &source).unwrap();
    let body = extract_markdown(&source).unwrap().body;
    (path, body)
}

fn directive_line(diags: &[MarkdownDiagnostic]) -> Option<u32> {
    diags.iter().find_map(|d| match d {
        MarkdownDiagnostic::Generic {
            location: Some(loc),
            ..
        } if d.code() == "ZB012" => loc.line,
        _ => None,
    })
}

/// Unknown directive on file line 11 (body line 3).
const UNKNOWN_DIRECTIVE_BODY: &str = "Intro.\n\n:::bogus\n\nInside.\n\n:::\n";

#[test]
fn unknown_directive_warning_reports_file_line() {
    let tmp = tempfile::tempdir().unwrap();
    let (path, body) = write_doc(tmp.path(), UNKNOWN_DIRECTIVE_BODY);
    let mut p = pipeline(tmp.path());
    compile_mdx_to_jsx_module_cached_with_deps(&body, &path, None, Some(&mut p)).unwrap();
    let diags = p.take_markdown_diagnostics();
    assert_eq!(directive_line(&diags), Some(11), "{diags:#?}");
}

#[test]
fn unknown_directive_warning_reports_file_line_without_cache_wrapper() {
    let tmp = tempfile::tempdir().unwrap();
    let (path, body) = write_doc(tmp.path(), UNKNOWN_DIRECTIVE_BODY);
    let mut p = pipeline(tmp.path());
    let opts = MdxJsxOptions::default()
        .with_filename(path.display().to_string())
        .with_source_path(&path);
    mdx_to_jsx_module_with_pipeline(&body, opts, &mut p).unwrap();
    let diags = p.take_markdown_diagnostics();
    assert_eq!(directive_line(&diags), Some(11), "{diags:#?}");
}

/// A cache hit replays the stored diagnostics; the replay must also carry
/// the CURRENT file's offset — the frontmatter can change length while
/// the body (the cache key) stays byte-identical.
#[test]
fn cache_hit_after_frontmatter_growth_reports_current_file_line() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = MdxModuleCache::default();
    let (path, body) = write_doc(tmp.path(), UNKNOWN_DIRECTIVE_BODY);
    let mut p = pipeline(tmp.path());
    compile_mdx_to_jsx_module_cached(&body, &path, Some(&cache), Some(&mut p)).unwrap();
    assert_eq!(directive_line(&p.take_markdown_diagnostics()), Some(11));

    // Two more frontmatter lines, same body.
    // `body` already starts with the blank line that followed `---`.
    let source = format!("---\ntitle: T\na: 1\nb: 2\nc: 3\nd: 4\ne: 5\nf: 6\n---\n{body}");
    fs::write(&path, &source).unwrap();
    let mut p = pipeline(tmp.path());
    compile_mdx_to_jsx_module_cached(&body, &path, Some(&cache), Some(&mut p)).unwrap();
    assert_eq!(directive_line(&p.take_markdown_diagnostics()), Some(13));
}

#[test]
fn parse_error_reports_file_line() {
    let tmp = tempfile::tempdir().unwrap();
    // Unclosed JSX tag on file line 11 (body line 3).
    let (path, body) = write_doc(tmp.path(), "Intro.\n\nSome <b>text</i> here.\n");
    let mut p = pipeline(tmp.path());
    let err = compile_mdx_to_jsx_module_cached_with_deps(&body, &path, None, Some(&mut p))
        .expect_err("mismatched closing tag must fail to parse")
        .to_string();
    assert!(
        err.contains(": 11:"),
        "parse error must name file line 11: {err}"
    );
}

#[test]
fn file_without_frontmatter_is_unchanged() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("content");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.mdx");
    fs::write(&path, UNKNOWN_DIRECTIVE_BODY).unwrap();
    let mut p = pipeline(tmp.path());
    compile_mdx_to_jsx_module_cached_with_deps(UNKNOWN_DIRECTIVE_BODY, &path, None, Some(&mut p))
        .unwrap();
    assert_eq!(directive_line(&p.take_markdown_diagnostics()), Some(3));
}
