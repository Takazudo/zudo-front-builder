//! Real owned-runtime SSR builds, registered in the unlocked heavy lane. The
//! `diagnostics` fixture checks build-only render diagnostics: authored span,
//! structural context and generated stack, with no staging path as location.

use std::fs;
use std::path::Path;
use std::process::Command;
use zfb_test_utils::zfb_binary;

fn copy_dir(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let target = destination.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[test]
fn ssr_basic_builds_through_owned_runtime() {
    let temp = tempfile::tempdir().unwrap();
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/zudo-react-build/ssr-basic");
    copy_dir(&fixture, temp.path());
    let output = Command::new(zfb_binary!())
        .arg("build")
        .current_dir(temp.path())
        .output()
        .expect("spawn zfb build");
    assert!(
        output.status.success(),
        "zfb build failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let html =
        fs::read_to_string(temp.path().join("dist/index.html")).expect("read emitted home page");
    assert!(html.contains("<h1>Owned runtime SSR</h1>"), "{html}");
    assert_eq!(
        html.matches("<!doctype html>").count() + html.matches("<!DOCTYPE html>").count(),
        1,
        "{html}"
    );
    assert!(html.contains("<title>Owned SSR fixture</title>"), "{html}");
    assert!(html.contains("/assets/"), "head assets missing: {html}");
    assert!(
        !html.contains("data-zfb-island"),
        "ordinary page must not carry hydration marker: {html}"
    );
}

#[test]
fn markdown_page_and_mdx_collection_render_through_owned_runtime() {
    let temp = tempfile::tempdir().unwrap();
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/zudo-react-build/md-mdx");
    copy_dir(&fixture, temp.path());
    let output = Command::new(zfb_binary!())
        .arg("build")
        .current_dir(temp.path())
        .output()
        .expect("spawn zfb build");
    assert!(
        output.status.success(),
        "zfb build failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let markdown =
        fs::read_to_string(temp.path().join("dist/about/index.html")).expect("read Markdown page");
    assert!(markdown.contains("Markdown page heading"), "{markdown}");
    assert!(markdown.contains("<meta charset=\"utf-8\""), "{markdown}");
    assert!(
        markdown.contains("<span style=\"color:"),
        "highlight markup missing or escaped: {markdown}"
    );
    assert!(
        !markdown.contains("data-zfb-content-fallback"),
        "{markdown}"
    );

    let mdx = fs::read_to_string(temp.path().join("dist/posts/entry/index.html"))
        .expect("read MDX collection page");
    assert!(mdx.contains("Collection heading"), "{mdx}");
    assert!(mdx.contains("class=\"authored-jsx\""), "{mdx}");
    assert!(mdx.contains("highlighted"), "{mdx}");
    assert!(
        mdx.contains("<span style=\"color:"),
        "highlight markup missing or escaped: {mdx}"
    );
    assert!(!mdx.contains("data-zfb-content-fallback"), "{mdx}");
    // #3621: a highlighted line quoting an island marker stays display-only text.
    assert!(
        mdx.contains("data-zfb-island=&quot;[^&quot;]*&quot;"),
        "quoted island marker missing from highlighted code: {mdx}"
    );
    assert!(
        mdx.contains("&lt;div data-zfb-island=&quot;Demo&quot;&gt;"),
        "escaped island tag missing from highlighted code: {mdx}"
    );
    assert!(
        !mdx.contains("data-zfb-island=\"") && !mdx.contains("<!--zr:1:"),
        "highlighted code created a reserved boundary: {mdx}"
    );
}

#[test]
fn owned_island_build_emits_matching_wrappers_and_bundle() {
    let temp = tempfile::tempdir().unwrap();
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/zudo-react-build/island");
    copy_dir(&fixture, temp.path());
    let output = Command::new(zfb_binary!())
        .arg("build")
        .current_dir(temp.path())
        .output()
        .expect("spawn zfb build");
    assert!(
        output.status.success(),
        "zfb build failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let html = fs::read_to_string(temp.path().join("dist/index.html")).unwrap();
    let outside = html.split("<div data-zfb-island=").next().unwrap();
    assert!(outside.contains("<strong>node-free</strong>"), "{html}");
    assert!(!outside.contains("<!--zr:1:"), "{html}");
    assert!(html.contains("data-zfb-island=\"Counter\""), "{html}");
    assert!(
        html.contains("data-zfb-island-skip-ssr=\"SkipCounter\""),
        "{html}"
    );
    assert!(html.contains("data-zfb-transport=\"json/1\""), "{html}");
    assert!(
        html.contains("data-zfb-protocol=\"zudo-react/1\""),
        "{html}"
    );
    assert!(html.contains("data-zfb-build=\""), "{html}");
    let build = html
        .split("data-zfb-build=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("island build identity");
    assert!(!build.is_empty());
    assert!(
        html.contains("data-props=\"{&quot;label&quot;:&quot;ready&quot;}\""),
        "{html}"
    );
    assert!(html.contains("<!--zr:1:"), "{html}");
    assert!(html.contains("<p>Waiting</p>"), "{html}");
    let assets = temp.path().join("dist/assets");
    let island_assets: Vec<_> = fs::read_dir(&assets)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.starts_with("islands-")
                        && !name.starts_with("islands-chunk-")
                        && name.ends_with(".js")
                })
        })
        .collect();
    assert_eq!(
        island_assets.len(),
        1,
        "expected one hashed island entry: {island_assets:?}"
    );
    let filename = island_assets[0].file_name().unwrap().to_str().unwrap();
    assert!(
        html.contains(&format!("/assets/{filename}")),
        "HTML must load emitted bundle: {html}"
    );
    let bundle = fs::read_to_string(&island_assets[0]).unwrap();
    assert!(
        bundle.contains(build),
        "browser bundle identity differs from SSR"
    );
    assert!(
        bundle.contains("zudo-react/1"),
        "owned runtime absent from browser bundle"
    );
    assert!(
        !bundle.contains("from \"preact\""),
        "Preact import in owned bundle"
    );
}

#[test]
fn owned_island_build_rejects_conflicting_display_name() {
    let temp = tempfile::tempdir().unwrap();
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/zudo-react-build/island");
    copy_dir(&fixture, temp.path());
    let component = temp.path().join("components/counter.tsx");
    let source = fs::read_to_string(&component).unwrap();
    fs::write(&component, format!("{source}\n(Counter as typeof Counter & {{ displayName?: string }}).displayName = \"Wrong\";\n")).unwrap();
    let output = Command::new(zfb_binary!())
        .arg("build")
        .current_dir(temp.path())
        .output()
        .expect("spawn zfb build");
    assert!(
        !output.status.success(),
        "conflicting displayName should fail the build"
    );
    let diagnostic = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        diagnostic.contains("ZR_ISLAND_IDENTITY") && diagnostic.contains("Wrong"),
        "{diagnostic}"
    );
}

/// Build-only (no preceding `zfb check`) run of the `diagnostics` fixture after
/// `edit` rewrites it. Returns the CLI's combined output of the failed build.
fn failed_diagnostics_build(edit: impl FnOnce(&Path)) -> String {
    let temp = tempfile::tempdir().unwrap();
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/zudo-react-build/diagnostics");
    copy_dir(&fixture, temp.path());
    edit(temp.path());
    let output = Command::new(zfb_binary!())
        .arg("build")
        .current_dir(temp.path())
        .output()
        .expect("spawn zfb build");
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!output.status.success(), "build should fail:\n{text}");
    text
}

fn assert_no_internal_primary_location(output: &str) {
    for leaked in [
        "zfb-bundler-",
        "zfb-shadow-session-",
        "[zfb-render-diagnostic]",
        " — internal frame zfb-",
    ] {
        assert!(!output.contains(leaked), "leaked {leaked:?}:\n{output}");
    }
}

fn replace_in(root: &Path, file: &str, from: &str, to: &str) {
    let path = root.join(file);
    let source = fs::read_to_string(&path).unwrap();
    assert!(source.contains(from), "{file} lacks {from:?}");
    fs::write(&path, source.replace(from, to)).unwrap();
}

#[test]
fn build_only_dialect_error_reports_the_authored_element_span() {
    let output = failed_diagnostics_build(|_| {});
    // One framed error at the authored element span.
    assert_eq!(
        output
            .matches(
                "error: [zudo-react] ZR_PROP_DIALECT render static-render root[1]: use `autocomplete` instead of `autoComplete`\n --> components/search-field.tsx:4:7\n"
            )
            .count(),
        1,
        "{output}"
    );
    // The worker's structural message follows the frame; the generated-bundle
    // stack is shown only with `--verbose`.
    assert!(
        output.contains(
            "ZR_PROP_DIALECT: input.autoComplete (use `autocomplete` instead of `autoComplete`) at root[1] in static render"
        ),
        "{output}"
    );
    assert!(!output.contains("file:///zfb/bundle.mjs:"), "{output}");
    assert_no_internal_primary_location(&output);
}

#[test]
fn build_only_charset_error_points_at_the_layout() {
    let output = failed_diagnostics_build(|root| {
        replace_in(
            root,
            "layouts/document.tsx",
            "<meta charset=",
            "<meta charSet=",
        );
        replace_in(
            root,
            "components/search-field.tsx",
            "autoComplete=",
            "autocomplete=",
        );
    });
    assert!(
        output.contains(
            "error: [zudo-react] ZR_PROP_DIALECT render static-render root[0][0]: use `charset` instead of `charSet`\n --> layouts/document.tsx:5:9\n"
        ),
        "{output}"
    );
    assert_no_internal_primary_location(&output);
}

#[test]
fn build_only_h_description_keeps_structural_context_without_a_span() {
    let output = failed_diagnostics_build(|root| {
        fs::write(
            root.join("components/search-field.tsx"),
            "import { h } from \"@takazudo/zfb/zudo-react\";\n\nexport function SearchField() {\n  return h(\"form\", { role: \"search\" }, h(\"input\", { name: \"q\", autoComplete: \"off\" }));\n}\n",
        )
        .unwrap();
    });
    assert!(
        output.contains(
            "[zudo-react] ZR_PROP_DIALECT render static-render root[1]: use `autocomplete` instead of `autoComplete`"
        ),
        "{output}"
    );
    assert!(!output.contains(" — at "), "{output}");
    assert!(!output.contains("search-field.tsx:"), "{output}");
    assert_no_internal_primary_location(&output);
}

const PREACT_PRAGMA_WARNING: &str = "zfb warn: ZB005 components/search-field.tsx:1:5: per-file `@jsxImportSource preact` pragma overrides the project's JSX import source";

fn add_preact_pragma(root: &Path) {
    replace_in(
        root,
        "components/search-field.tsx",
        "export function SearchField",
        "/** @jsxImportSource preact */\nexport function SearchField",
    );
    replace_in(
        root,
        "components/search-field.tsx",
        "autoComplete=",
        "autocomplete=",
    );
}

#[test]
fn foreign_pragma_without_preact_is_named_before_the_unresolved_runtime() {
    let output = failed_diagnostics_build(add_preact_pragma);
    let warning = output
        .find(PREACT_PRAGMA_WARNING)
        .unwrap_or_else(|| panic!("missing pragma warning:\n{output}"));
    assert!(
        output.contains(
            "Remove the pragma, or change it to `@jsxImportSource @takazudo/zfb/zudo-react`"
        ),
        "{output}"
    );
    let unresolved = output
        .find("Could not resolve \"preact/jsx-runtime\"")
        .unwrap_or_else(|| panic!("expected the esbuild failure:\n{output}"));
    assert!(warning < unresolved, "{output}");
    assert_eq!(output.matches(PREACT_PRAGMA_WARNING).count(), 1, "{output}");
}

#[test]
fn foreign_pragma_with_a_resolvable_runtime_is_named_before_the_render_failure() {
    // Stand-in for a still-installed Preact: the pragma's runtime resolves and
    // returns objects the owned renderer rejects.
    let output = failed_diagnostics_build(|root| {
        add_preact_pragma(root);
        fs::create_dir_all(root.join("shim")).unwrap();
        fs::write(
            root.join("shim/preact-jsx-runtime.js"),
            "export function jsx(type, props) {\n  return { type, props };\n}\nexport const jsxs = jsx;\nexport const Fragment = \"fragment\";\n",
        )
        .unwrap();
        fs::write(
            root.join("tsconfig.json"),
            "{\n  \"compilerOptions\": {\n    \"jsx\": \"react-jsx\",\n    \"jsxImportSource\": \"@takazudo/zfb/zudo-react\",\n    \"baseUrl\": \".\",\n    \"paths\": { \"preact/jsx-runtime\": [\"./shim/preact-jsx-runtime.js\"] }\n  }\n}\n",
        )
        .unwrap();
    });
    let warning = output
        .find(PREACT_PRAGMA_WARNING)
        .unwrap_or_else(|| panic!("missing pragma warning:\n{output}"));
    let render = output
        .find("ZR_")
        .unwrap_or_else(|| panic!("expected a render diagnostic:\n{output}"));
    assert!(warning < render, "{output}");
    assert!(!output.contains("Could not resolve"), "{output}");
}

/// #5212: half of a surrogate pair (a summary cut in the middle of an emoji)
/// is written as U+FFFD, as the Encoding Standard says, instead of failing
/// the whole build with "stream did not contain valid UTF-8".
#[test]
fn a_lone_surrogate_in_rendered_text_builds_as_a_replacement_character() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir_all(temp.path().join("pages")).unwrap();
    fs::write(
        temp.path().join("pages/index.tsx"),
        "export default function Page() {\n  const cut = \"\\u{1F600} smile\".slice(0, 1);\n  return <html><body><p>{cut}|{\"ok\"}</p></body></html>;\n}\n",
    )
    .unwrap();
    let output = Command::new(zfb_binary!())
        .arg("build")
        .current_dir(temp.path())
        .output()
        .expect("spawn zfb build");
    assert!(
        output.status.success(),
        "zfb build failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let html = fs::read_to_string(temp.path().join("dist/index.html")).expect("read index");
    assert!(html.contains("<p>\u{FFFD}|ok</p>"), "{html}");
}
