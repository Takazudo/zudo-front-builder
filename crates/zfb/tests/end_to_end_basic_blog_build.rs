//! End-to-end regression test for issue #1354 (Test B) / #1361 — a full
//! `zfb build` against the in-repo `basic-blog` template, asserting the
//! emitted post/static pages and a representative sample of the enabled
//! markdown features' output markup.
//!
//! ## What this tests
//!
//! `crates/zfb/templates/basic-blog/` is the dogfood example shipped with
//! `zfb`: 3 posts (2 `.md` + `hello-zfb.mdx`) in the `blog` collection,
//! `pages/blog/[slug].tsx` (per-post route), plus the static routes
//! `pages/index.tsx` (home — lists every post), `pages/about.tsx`, and
//! `pages/404.tsx` (emits a flat `dist/404.html`, not `dist/404/index.html`
//! — see that file's own header comment). A full build emits 6 pages.
//! The template selects zudo-wind in `zfb.config.ts`, so this build also
//! exercises the owned CSS engine with its project-defined tokens and reset.
//!
//! `content/blog/markdown-showcase.md` renders one example of every
//! markdown feature the template's `zfb.config.ts` `markdown` block turns
//! on (task lists, footnotes, GitHub-style alerts, code enrichment, and the
//! heading-marker TOC — see that post and `zfb.config.ts` for the mapping),
//! so this test reads the built showcase page and asserts each feature's
//! emitted markup is present.
//!
//! This test previously lived as a dormant, `#[ignore]`d unit-test stub at
//! `crates/zfb/src/commands/build.rs` (see git history) — a lib unit test
//! can never see `CARGO_BIN_EXE_zfb` / `zfb_binary!()` (only integration
//! tests get that env var; see `zfb-test-utils/src/lib.rs`), so it could
//! never actually spawn the binary. This file replaces it with a real
//! integration test.
//!
//! ## Fixture handling
//!
//! The template is copied into a fresh `tempfile::tempdir` per run (copy
//! precedent: `content_snapshot_no_deferred.rs`) so parallel/repeat test
//! runs don't stomp on a shared `dist/`, and so the test never writes into
//! the checked-in `templates/basic-blog/` tree.
//!
//! ## No pnpm install required
//!
//! `zfb build` needs no project-level `node_modules`: when none is present,
//! the embedded `@takazudo/zfb` and `@takazudo/zfb-runtime` packages
//! (staged into the binary by `crates/zfb/build.rs`) are extracted on demand
//! (`render_pipeline::embedded_node_modules`); bundling (Rolldown) and wind
//! run inside `zfb`. This mirrors
//! `content_snapshot_no_deferred.rs`, which
//! runs `zfb build` with no extra env vars for the same reason.
//!
//! ## Skip behaviour
//!
//! A zfb built without the embedded V8 host (`"direct-v8 = off"`) skips
//! through `zfb_test_utils::skip_if_v8_off`: locally only, it fails in CI.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use zfb_test_utils::zfb_binary;

/// Point the child at `dir` for temp files. Unix `temp_dir` reads `TMPDIR`;
/// Windows reads `TMP` and `TEMP`.
fn isolate_process_temp(command: &mut Command, dir: &Path) {
    command.env("TMPDIR", dir).env("TMP", dir).env("TEMP", dir);
}

fn posix_metafile_key(input: &str) -> String {
    input.replace('\\', "/")
}

/// The 3 post slugs in `templates/basic-blog/content/blog/` (filename stem,
/// per `zfb_content::collection::derive_slug_for_file`).
const POST_SLUGS: [&str; 3] = ["hello-zfb", "markdown-showcase", "styling-with-zudo-wind"];

/// Substrings expected in the built `markdown-showcase` page, one per
/// enabled markdown feature it demonstrates. Paired with a label naming the
/// `zfb.config.ts` `markdown` key (or "core behaviour" for features that
/// need no config) each substring proves, so a failure names the feature
/// rather than just the missing bytes.
const SHOWCASE_FEATURE_MARKUP: [(&str, &str); 13] = [
    ("<table>", "GFM tables (markdown.gfm.table, default on)"),
    (
        "<del>",
        "GFM strikethrough (markdown.gfm.strikethrough, default on)",
    ),
    (
        // The URL-as-link-text form only an autolink produces — the post's
        // explicit `[GFM constructs docs](https://zfb...)` link shares the
        // href but not the text, so a plain-href needle would not prove
        // autolinking happened.
        "<a href=\"https://zfb.zudolab.dev\">https://zfb.zudolab.dev</a>",
        "GFM autolink literal (markdown.gfm.autolinkLiteral, default on)",
    ),
    (
        "type=\"checkbox\" disabled",
        "GFM task list checkbox (markdown.gfm.taskListItem)",
    ),
    (
        "data-footnotes",
        "GFM footnotes section (markdown.gfm.footnoteDefinition)",
    ),
    (
        "data-footnote-ref",
        "GFM footnote reference marker (markdown.gfm.footnoteDefinition)",
    ),
    (
        "data-component=\"note\"",
        "githubAlerts NOTE component (markdown.features.githubAlerts)",
    ),
    (
        "data-component=\"warning\"",
        "githubAlerts WARNING component (markdown.features.githubAlerts)",
    ),
    (
        "code-block-title",
        "codeEnrichment title bar (markdown.features.codeEnrichment)",
    ),
    (
        "data-line-highlight=\"true\"",
        "codeEnrichment line highlight (markdown.features.codeEnrichment)",
    ),
    (
        "data-line-diff=\"added\"",
        "codeEnrichment diff marker, added line (markdown.features.codeEnrichment)",
    ),
    (
        "data-line-diff=\"removed\"",
        "codeEnrichment diff marker, removed line (markdown.features.codeEnrichment)",
    ),
    (
        "highlighted-word",
        "codeEnrichment word highlight (markdown.features.codeEnrichment)",
    ),
];

fn template_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("templates")
        .join("basic-blog")
}

/// `true` when the non-zero build is a known-skip (no embedded V8 / no
/// esbuild binary), matching the skip pattern used
/// across the sibling build-command tests.
fn is_known_skip(combined: &str) -> bool {
    zfb_test_utils::skip_if_v8_off("end_to_end_basic_blog_build", combined)
}

/// Recursive directory copy (files only; creates target subdirs as needed).
/// Skips `node_modules`/`dist`/`.zfb-build` — none exist in the checked-in
/// template, but this keeps the helper safe if that ever changes.
fn copy_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if matches!(name.to_str(), Some("node_modules" | "dist" | ".zfb-build")) {
            continue;
        }
        let ty = entry.file_type()?;
        let dst_path = dst.join(&name);
        if ty.is_dir() {
            copy_dir(&entry.path(), &dst_path)?;
        } else {
            fs::copy(entry.path(), &dst_path)?;
        }
    }
    Ok(())
}

/// Asserts `path` exists and contains a non-empty `<main` element.
fn assert_page_has_nonempty_main(path: &Path, label: &str) {
    assert!(
        path.exists(),
        "{label}: expected emitted page at {}",
        path.display()
    );
    let html = fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("{label}: read {}: {e}", path.display()));
    let main_start = html.find("<main").unwrap_or_else(|| {
        panic!(
            "{label}: expected a <main element in {}\n--- html ---\n{html}",
            path.display()
        )
    });
    // Find the end of the opening `<main ...>` tag, then the very next
    // char after it — a non-empty body means the immediate next chunk
    // isn't the matching `</main>` close.
    let after_open = &html[main_start..];
    let tag_close = after_open.find('>').unwrap_or_else(|| {
        panic!(
            "{label}: malformed <main tag (no closing `>`) in {}",
            path.display()
        )
    });
    let body = &after_open[tag_close + 1..];
    let trimmed = body.trim_start();
    assert!(
        !trimmed.is_empty() && !trimmed.starts_with("</main>"),
        "{label}: <main> element must be non-empty in {}\n--- html ---\n{html}",
        path.display()
    );
}

/// Reads the built `markdown-showcase` page and asserts every
/// [`SHOWCASE_FEATURE_MARKUP`] substring is present, plus that the
/// `headingMarkerToc` feature actually generated a list right after the
/// `TOC` heading (not just that the heading itself has an `id`).
fn assert_showcase_feature_markup(dist: &Path) {
    let path = dist
        .join("blog")
        .join("markdown-showcase")
        .join("index.html");
    let html = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));

    for (needle, feature) in SHOWCASE_FEATURE_MARKUP {
        assert!(
            html.contains(needle),
            "markdown-showcase: expected {feature} markup `{needle}` in {}\n--- html ---\n{html}",
            path.display()
        );
    }

    // The heading-marker TOC (markdown.features.headingMarkerToc) inserts a
    // `<ul>` of links right after the `## TOC` heading (`id="toc"`) — assert
    // the list is close enough after the heading to be that generated list,
    // not some unrelated later list on the page.
    let toc_heading = html.find("id=\"toc\"").unwrap_or_else(|| {
        panic!(
            "markdown-showcase: expected the TOC heading (headingMarkerToc, id=\"toc\") in {}\n\
             --- html ---\n{html}",
            path.display()
        )
    });
    let after_heading = &html[toc_heading..];
    let list_offset = after_heading.find("<ul>").unwrap_or_else(|| {
        panic!(
            "markdown-showcase: expected a generated <ul> right after the TOC heading \
             (headingMarkerToc) in {}\n--- html ---\n{html}",
            path.display()
        )
    });
    assert!(
        list_offset < 200,
        "markdown-showcase: the <ul> found after id=\"toc\" is {list_offset} bytes away — too \
         far to be the headingMarkerToc-generated list in {}\n--- html ---\n{html}",
        path.display()
    );
}

fn build_site(root: &Path) -> bool {
    let output = Command::new(zfb_binary!())
        .arg("build")
        .current_dir(root)
        .output()
        .expect("spawn zfb binary");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = format!("{stdout}{stderr}");

    if !output.status.success() {
        if is_known_skip(&combined) {
            eprintln!(
                "[end_to_end_basic_blog_build] zfb build exited non-zero with \
                 a known-skip indicator (V8/esbuild unavailable); \
                 skipping test.\nstdout: {stdout}\nstderr: {stderr}"
            );
            return false;
        }
        panic!(
            "zfb build failed unexpectedly in {root:?}.\n\
             status: {:?}\nstdout: {stdout}\nstderr: {stderr}",
            output.status,
        );
    }

    true
}

/// Runs a full `zfb build` on a fresh copy of `templates/basic-blog/` and
/// asserts the home/about/404 static pages and the 3 post pages are all
/// emitted with a non-empty `<main>`, and that the markdown-showcase post
/// carries the emitted markup for every enabled markdown feature it
/// demonstrates.
///
/// Level 4 (real `zfb build` process e2e), tier T1 — serialized via the
/// `e2e-heavy` nextest test-group alongside the other build-command
/// binaries (`.config/nextest.toml`).
#[test]
fn end_to_end_basic_blog_build() {
    let tmp = tempfile::tempdir().expect("create tempdir for basic-blog copy");
    let root = tmp.path();
    copy_dir(&template_dir(), root).expect("copy templates/basic-blog into tempdir");

    // Inject the zfb#1729 regression fixture: an MDX post that wraps the
    // `<Note>` island (from `components/callout.tsx`, resolved through the
    // project's `mdx-components.tsx` map) around a code demo whose
    // highlighted template used to leak a bare `{\d}` expression. Pre-fix
    // that tripped the bundler's downstream-parser gate and degraded the
    // WHOLE page to the `<pre data-zfb-content-fallback>` shape; the
    // emitter now recovers the shape as a string literal so the page
    // renders normally.
    fs::write(
        root.join("content")
            .join("blog")
            .join("token-leak-demo.mdx"),
        include_str!("fixtures/token_leak_demo.mdx"),
    )
    .expect("write token-leak-demo fixture post");

    if !build_site(root) {
        return;
    }

    let dist = root.join("dist");

    assert_page_has_nonempty_main(&dist.join("index.html"), "home page /");
    assert_page_has_nonempty_main(&dist.join("about").join("index.html"), "about page /about");
    // pages/404.tsx emits a flat dist/404.html, not dist/404/index.html —
    // see that file's own header comment and `commands/preview.rs`, which
    // serves it as the project's 404 body from that exact path.
    assert_page_has_nonempty_main(&dist.join("404.html"), "404 page");

    for slug in POST_SLUGS {
        let path = dist.join("blog").join(slug).join("index.html");
        assert_page_has_nonempty_main(&path, &format!("post page /blog/{slug}"));
    }

    assert_showcase_feature_markup(&dist);

    // zfb#1729 build-level proof: the token-leak-demo post's island +
    // code demo must render as real content, NOT degrade to the
    // whole-page fallback.
    let leak_page = dist.join("blog").join("token-leak-demo").join("index.html");
    assert_page_has_nonempty_main(&leak_page, "post page /blog/token-leak-demo");
    let leak_html = fs::read_to_string(&leak_page)
        .unwrap_or_else(|e| panic!("read {}: {e}", leak_page.display()));
    assert!(
        !leak_html.contains("data-zfb-content-fallback"),
        "zfb#1729: token-leak-demo must NOT render the <pre data-zfb-content-fallback> \
         shape — the emitter recovered the bare `{{\\d}}` expression, so the content \
         bridge must have compiled cleanly.\n--- html ---\n{leak_html}"
    );
    assert!(
        !leak_html.contains("[zfb fallback render]"),
        "zfb#1729: token-leak-demo must NOT carry the raw-body fallback marker.\n\
         --- html ---\n{leak_html}"
    );
    // The `<Note>` island actually rendered (proves real MDX evaluation,
    // not the raw-body fallback which would omit the component entirely).
    // `<Note>` resolves to `components/callout.tsx`'s `Callout` component
    // with `variant="note"`, which stamps this hook.
    assert!(
        leak_html.contains("data-component=\"note\""),
        "zfb#1729: the <Note> island (components/callout.tsx) must render in \
         token-leak-demo (its `data-component=\"note\"` hook must be present), proving \
         the page did not fall back.\n--- html ---\n{leak_html}"
    );
    // The recovered code bytes survive to the rendered HTML.
    assert!(
        leak_html.contains("\\d"),
        "zfb#1729: the recovered `\\d` code bytes must survive to the rendered HTML.\n\
         --- html ---\n{leak_html}"
    );
}

/// Level 4: exercise the embedded templates through the public scaffold and
/// build commands. A per-call spread of the built-ins masks every marker
/// except `em`, which has no built-in component.
#[test]
fn scaffolded_posts_inherit_project_components() {
    for (template, collection) in [("basic-blog", "blog"), ("node-free", "posts")] {
        let tmp = tempfile::tempdir().unwrap();
        let scaffold = Command::new(zfb_binary!())
            .args(["new", "site", "--template", template])
            .current_dir(tmp.path())
            // Keep the generated basic-blog offline, like the template build above.
            .env("PATH", tmp.path())
            .output()
            .unwrap();
        assert!(scaffold.status.success(), "{template}: {scaffold:?}");
        let root = tmp.path().join("site");
        let map = root.join("mdx-components.tsx");
        if map.exists() {
            fs::rename(&map, root.join("components/alerts.tsx")).unwrap();
        } else {
            fs::write(root.join("components/alerts.tsx"), "export default {};").unwrap();
        }
        fs::write(
            map,
            r#"import alerts from "./components/alerts";
export default {
  ...alerts,
  h2: (props) => <h2 {...props} data-global="h2" />,
  p: (props) => <p {...props} data-global="p" />,
  strong: (props) => <strong {...props} data-global="strong" />,
  em: (props) => <em {...props} data-global="em" />,
};"#,
        )
        .unwrap();
        for ext in ["md", "mdx"] {
            fs::write(
                root.join(format!("content/{collection}/probe-{ext}.{ext}")),
                "---\ntitle: Probe\ndate: 2026-01-02\n---\n\n## Section\n\n**Bold** and *italic*.\n",
            )
            .unwrap();
        }
        fs::write(
            root.join("pages/local.tsx"),
            r#"export async function getStaticProps({ content }) {
  const post = await content.get("COLLECTION", "probe-md");
  return { props: { prepared: await content.prepare(post.ref) } };
}
function LocalStrong(props) {
  return <strong {...props} data-local="strong" />;
}
export default function Page({ prepared }) {
  return <html><body><prepared.Content components={{ strong: LocalStrong }} /></body></html>;
}"#
            .replace("COLLECTION", collection),
        )
        .unwrap();

        if !build_site(&root) {
            return;
        }
        let dist = root.join("dist");
        for route in [
            format!("{collection}/probe-md"),
            format!("{collection}/probe-mdx"),
            "local".to_string(),
        ] {
            let html = fs::read_to_string(dist.join(&route).join("index.html")).unwrap();
            for marker in [
                r#"data-global="h2""#,
                r#"data-global="p""#,
                r#"data-global="em""#,
                r#"id="section""#,
                "href=\"#section\"",
                "Bold",
                "italic",
            ] {
                assert!(
                    html.contains(marker),
                    "{template}/{route} missing {marker}: {html}"
                );
            }
            assert_eq!(
                html.contains(r#"data-global="strong""#),
                route != "local",
                "{template}/{route}: {html}"
            );
            assert_eq!(
                html.contains(r#"data-local="strong""#),
                route == "local",
                "{template}/{route}: {html}"
            );
        }
        if template == "basic-blog" {
            assert_showcase_feature_markup(&dist);
        }
    }
}

/// R13 (#5215): the node-free starter keeps building after an unrelated
/// package is installed. 10.1.0 used the embedded runtime only when the
/// project had no `node_modules` at all, so `npm i dayjs` made every build
/// fail with `Could not resolve "@takazudo/zfb-runtime/server"`.
#[test]
fn node_free_project_builds_after_an_unrelated_install() {
    let tmp = tempfile::tempdir().unwrap();
    let scaffold = Command::new(zfb_binary!())
        .args(["new", "site", "--template", "node-free"])
        .current_dir(tmp.path())
        .env("PATH", tmp.path())
        .output()
        .unwrap();
    assert!(scaffold.status.success(), "{scaffold:?}");
    let root = tmp.path().join("site");
    let dayjs = root.join("node_modules/dayjs");
    fs::create_dir_all(&dayjs).unwrap();
    fs::write(
        dayjs.join("package.json"),
        r#"{"name":"dayjs","version":"1.0.0","main":"index.js"}"#,
    )
    .unwrap();
    fs::write(
        dayjs.join("index.js"),
        "module.exports = { stamp: () => \"DAYJS_FROM_PROJECT\" };\n",
    )
    .unwrap();
    fs::write(
        root.join("pages/installed.tsx"),
        r#"import dayjs from "dayjs";
export default function Page() {
  return <html><body><main><p id="mark">{dayjs.stamp()}</p></main></body></html>;
}"#,
    )
    .unwrap();

    // The merged module view lives in the temp dir and must be gone after.
    let scratch_tmp = tmp.path().join("tmp");
    fs::create_dir_all(&scratch_tmp).unwrap();
    let mut command = Command::new(zfb_binary!());
    command.arg("build").current_dir(&root);
    isolate_process_temp(&mut command, &scratch_tmp);
    let output = command.output().expect("spawn zfb build");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if !output.status.success() && is_known_skip(&combined) {
        return;
    }
    assert!(output.status.success(), "build failed:\n{combined}");
    let html = fs::read_to_string(root.join("dist/installed/index.html"))
        .or_else(|_| fs::read_to_string(root.join("dist/installed.html")))
        .expect("installed page emitted");
    assert!(html.contains("DAYJS_FROM_PROJECT"), "{html}");
    assert!(
        root.join("dist/index.html").is_file(),
        "node-free home missing"
    );
    let leftovers: Vec<_> = fs::read_dir(&scratch_tmp)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name())
        .filter(|name| name.to_string_lossy().starts_with("zfb-node-modules-view-"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "module view left behind: {leftovers:?}"
    );
}

/// R13 review: a project that installed `@takazudo/zfb` but not
/// `@takazudo/zfb-runtime` gets the embedded runtime, and that runtime must
/// share the project's zudo-react instead of bundling the embedded copy too.
/// tsconfig `paths` switch the bundler to real-path resolution, so both
/// resolution modes are checked through the bundler's metafile.
#[test]
fn embedded_runtime_shares_the_projects_zudo_react() {
    for with_paths in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let scaffold = Command::new(zfb_binary!())
            .args(["new", "site", "--template", "node-free"])
            .current_dir(tmp.path())
            .env("PATH", tmp.path())
            .output()
            .unwrap();
        assert!(scaffold.status.success(), "{scaffold:?}");
        let root = tmp.path().join("site");
        let installed = root.join("node_modules/@takazudo/zfb");
        let workspace_zfb = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/zfb");
        copy_dir(&workspace_zfb.join("src"), &installed.join("src")).unwrap();
        fs::copy(
            workspace_zfb.join("package.json"),
            installed.join("package.json"),
        )
        .unwrap();
        if with_paths {
            fs::write(
                root.join("tsconfig.json"),
                r#"{"compilerOptions":{"jsx":"react-jsx","jsxImportSource":"@takazudo/zfb/zudo-react","baseUrl":".","paths":{"~/*":["./components/*"]}}}"#,
            )
            .unwrap();
        }
        fs::write(
            root.join("pages/scope.tsx"),
            r#"import { getScope } from "@takazudo/zfb/zudo-react";
export const probe = getScope;
export default function Page() {
  return <html><body><main><p id="mark">{typeof probe}</p></main></body></html>;
}"#,
        )
        .unwrap();

        let scratch_tmp = tmp.path().join("tmp");
        fs::create_dir_all(&scratch_tmp).unwrap();
        let mut command = Command::new(zfb_binary!());
        command
            .arg("build")
            .current_dir(&root)
            .env("ZFB_KEEP_BUILD_SHADOW", "1");
        isolate_process_temp(&mut command, &scratch_tmp);
        let output = command.output().expect("spawn zfb build");
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        if !output.status.success() && is_known_skip(&combined) {
            return;
        }
        assert!(output.status.success(), "paths={with_paths}:\n{combined}");

        let mut scope_modules = std::collections::BTreeSet::new();
        for kept in fs::read_dir(&scratch_tmp).unwrap().filter_map(Result::ok) {
            let metafile = kept.path().join(".zfb-metafile.json");
            let Ok(text) = fs::read_to_string(&metafile) else {
                continue;
            };
            let json: serde_json::Value = serde_json::from_str(&text).unwrap();
            for input in json["inputs"].as_object().unwrap().keys() {
                if posix_metafile_key(input).contains("zudo-react/scope.") {
                    scope_modules.insert(input.clone());
                }
            }
        }
        assert_eq!(
            scope_modules.len(),
            1,
            "paths={with_paths}: zudo-react bundled more than once: {scope_modules:?}"
        );
    }
}

fn write_island_project(root: &Path, raw_import: bool, with_paths: bool) {
    fs::create_dir_all(root.join("pages")).unwrap();
    fs::create_dir_all(root.join("components")).unwrap();
    fs::write(root.join("zfb.config.json"), r#"{ "wind": false }"#).unwrap();
    fs::write(
        root.join("pages/index.tsx"),
        r#"import { Island } from "@takazudo/zfb";
import { ClientRouter } from "@takazudo/zfb-runtime";
import { ProbeIsland } from "../components/probe-island";
export default function HomePage() {
  return (
    <html lang="en">
      <head><meta charset="utf-8" /><title>probe</title><ClientRouter /></head>
      <body><Island when="load"><ProbeIsland /></Island></body>
    </html>
  );
}"#,
    )
    .unwrap();
    let (import, text) = if raw_import {
        fs::write(root.join("components/note.txt"), "RAW_NOTE").unwrap();
        ("import note from \"./note.txt?raw\";\n", "{note}")
    } else {
        ("", "plain")
    };
    fs::write(
        root.join("components/probe-island.tsx"),
        format!(
            "\"use client\";\n{import}export function ProbeIsland() {{\n  return <button id=\"probe\" type=\"button\">{text}</button>;\n}}\n"
        ),
    )
    .unwrap();
    // A client script with the same imports exercises the client-script
    // bundle (and, with `?raw`, its preprocessing stage).
    fs::write(
        root.join("components/hello.client.ts"),
        format!(
            "import {{ signal }} from \"@takazudo/zfb/zudo-react\";\n{import}const mark = signal(\"CLIENT_SCRIPT_OK\");\nconsole.log(mark(), {});\n",
            if raw_import { "note" } else { "0" }
        ),
    )
    .unwrap();
    if with_paths {
        fs::write(
            root.join("tsconfig.json"),
            r#"{"compilerOptions":{"jsx":"react-jsx","jsxImportSource":"@takazudo/zfb/zudo-react","baseUrl":".","paths":{"~/*":["./components/*"]}}}"#,
        )
        .unwrap();
    }
}

fn assert_client_script_emitted(root: &Path, case: &str) {
    let client = root.join("dist/assets/client");
    let found = fs::read_dir(&client)
        .unwrap_or_else(|e| panic!("{case}: {}: {e}", client.display()))
        .filter_map(Result::ok)
        .any(|entry| {
            fs::read_to_string(entry.path()).is_ok_and(|code| code.contains("CLIENT_SCRIPT_OK"))
        });
    assert!(found, "{case}: client script not emitted");
}

fn install_workspace_package(root: &Path, package: &str) {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages")
        .join(package);
    let installed = root.join("node_modules/@takazudo").join(package);
    copy_dir(&source.join("src"), &installed.join("src")).unwrap();
    fs::copy(source.join("package.json"), installed.join("package.json")).unwrap();
}

/// R13: the islands bundle of a project whose `node_modules` lacks the zfb
/// packages. With nothing installed the embedded packages fill in (10.1.0
/// failed with `Could not resolve "@takazudo/zfb/runtime"`). With only
/// `@takazudo/zfb` installed, the embedded client router must import the
/// project's islands runtime and zudo-react, not a second copy, with and
/// without tsconfig `paths` and with and without the islands shadow (`?raw`).
#[test]
fn islands_bundle_fills_in_missing_zfb_packages_with_one_runtime() {
    for (zfb_installed, raw_import, with_paths) in [
        (false, false, false),
        (true, false, false),
        (true, false, true),
        (true, true, false),
        (true, true, true),
    ] {
        let case = format!("zfb={zfb_installed} raw={raw_import} paths={with_paths}");
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("site");
        write_island_project(&root, raw_import, with_paths);
        let dayjs = root.join("node_modules/dayjs");
        fs::create_dir_all(&dayjs).unwrap();
        fs::write(
            dayjs.join("package.json"),
            r#"{"name":"dayjs","version":"1.0.0"}"#,
        )
        .unwrap();
        if zfb_installed {
            install_workspace_package(&root, "zfb");
            install_workspace_package(&root, "zfb-slugify");
        }
        let meta_dir = tmp.path().join("meta");
        let scratch_tmp = tmp.path().join("tmp");
        fs::create_dir_all(&scratch_tmp).unwrap();
        let mut command = Command::new(zfb_binary!());
        command
            .arg("build")
            .current_dir(&root)
            .env("ZFB_DEBUG_ISLANDS_METAFILE_DIR", &meta_dir);
        isolate_process_temp(&mut command, &scratch_tmp);
        let output = command.output().expect("spawn zfb build");
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        if !output.status.success() && is_known_skip(&combined) {
            return;
        }
        assert!(output.status.success(), "{case}:\n{combined}");
        assert_client_script_emitted(&root, &case);

        let mut modules: std::collections::BTreeMap<&str, std::collections::BTreeSet<String>> =
            Default::default();
        for meta in fs::read_dir(&meta_dir).unwrap().filter_map(Result::ok) {
            let json: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(meta.path()).unwrap()).unwrap();
            for input in json["inputs"].as_object().unwrap().keys() {
                for (key, suffix) in [
                    ("islands runtime", "@takazudo/zfb/src/runtime.ts"),
                    ("zudo-react", "@takazudo/zfb/src/zudo-react/reactive.ts"),
                    ("client router", "zfb-runtime/src/client-router/router.ts"),
                ] {
                    if posix_metafile_key(input).ends_with(suffix) {
                        modules.entry(key).or_default().insert(input.clone());
                    }
                }
            }
        }
        for key in ["islands runtime", "zudo-react", "client router"] {
            assert_eq!(
                modules.get(key).map_or(0, |set| set.len()),
                1,
                "{case}: {key} bundled {:?}",
                modules.get(key)
            );
        }
        let leftovers: Vec<_> = fs::read_dir(&scratch_tmp)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name())
            .filter(|name| name.to_string_lossy().starts_with("zfb-node-modules-view-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "{case}: module view left behind: {leftovers:?}"
        );
    }
}

/// Recursive copy that keeps every entry (an installed package ships `dist/`).
fn copy_everything(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let target = dst.join(entry.file_name());
        if entry.path().is_dir() {
            copy_everything(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// R13 review: zfb packages supplied only through `NODE_PATH` count as
/// installed. The SSR bundle and the islands bundle both resolve them there,
/// not from the embedded fill-ins.
#[test]
fn node_path_supplied_zfb_packages_are_used_by_ssr_and_islands() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("site");
    write_island_project(&root, false, false);
    let dayjs = root.join("node_modules/dayjs");
    fs::create_dir_all(&dayjs).unwrap();
    fs::write(
        dayjs.join("package.json"),
        r#"{"name":"dayjs","version":"1.0.0"}"#,
    )
    .unwrap();
    let shared = tmp.path().join("shared");
    for package in ["zfb", "zfb-runtime", "zfb-slugify"] {
        install_workspace_package(&shared, package);
    }
    let hono = fs::canonicalize(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/zfb-runtime/node_modules/hono"),
    )
    .expect("hono installed for zfb-runtime");
    copy_everything(&hono, &shared.join("node_modules/hono")).unwrap();

    let meta_dir = tmp.path().join("meta");
    let scratch_tmp = tmp.path().join("tmp");
    fs::create_dir_all(&scratch_tmp).unwrap();
    let mut command = Command::new(zfb_binary!());
    command
        .arg("build")
        .current_dir(&root)
        .env("NODE_PATH", shared.join("node_modules"))
        .env("ZFB_KEEP_BUILD_SHADOW", "1")
        .env("ZFB_DEBUG_ISLANDS_METAFILE_DIR", &meta_dir);
    isolate_process_temp(&mut command, &scratch_tmp);
    let output = command.output().expect("spawn zfb build");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if !output.status.success() && is_known_skip(&combined) {
        return;
    }
    assert!(output.status.success(), "{combined}");

    let inputs_of = |metafile: &Path| -> Vec<String> {
        let json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(metafile).unwrap()).unwrap();
        json["inputs"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect()
    };
    let ssr: Vec<String> = fs::read_dir(&scratch_tmp)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path().join(".zfb-metafile.json"))
        .filter(|metafile| metafile.is_file())
        .flat_map(|metafile| inputs_of(&metafile))
        .collect();
    let islands: Vec<String> = fs::read_dir(&meta_dir)
        .unwrap()
        .filter_map(Result::ok)
        .flat_map(|entry| inputs_of(&entry.path()))
        .collect();
    for (bundle, inputs, suffix) in [
        ("ssr", &ssr, "@takazudo/zfb-runtime/src/server.ts"),
        ("ssr", &ssr, "@takazudo/zfb/src/zudo-react/scope.ts"),
        ("islands", &islands, "@takazudo/zfb/src/runtime.ts"),
        (
            "islands",
            &islands,
            "zfb-runtime/src/client-router/router.ts",
        ),
    ] {
        let found: Vec<_> = inputs
            .iter()
            .filter(|input| posix_metafile_key(input).ends_with(suffix))
            .collect();
        assert!(
            found.len() == 1 && posix_metafile_key(found[0]).contains("shared/node_modules/"),
            "{bundle}: {suffix} should come from NODE_PATH once: {found:?}"
        );
    }
}

/// R13 review: a site inside a pnpm workspace whose installs (the site's and
/// the workspace root's) lack the zfb packages. A `?raw` import widens the
/// islands shadow to the workspace root, which arms the stage-escape audit;
/// the merged view must pass it and keep one islands runtime.
#[test]
fn widened_workspace_shadow_fills_in_missing_zfb_packages() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("ws");
    fs::create_dir_all(workspace.join("node_modules/leftpad")).unwrap();
    fs::write(
        workspace.join("pnpm-workspace.yaml"),
        "packages:\n  - \"apps/*\"\n",
    )
    .unwrap();
    fs::write(
        workspace.join("package.json"),
        r#"{"name":"ws","private":true}"#,
    )
    .unwrap();
    fs::write(
        workspace.join("node_modules/leftpad/package.json"),
        r#"{"name":"leftpad","version":"1.0.0"}"#,
    )
    .unwrap();
    let root = workspace.join("apps/site");
    write_island_project(&root, true, true);
    fs::write(
        root.join("package.json"),
        r#"{"name":"site","private":true}"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("node_modules/dayjs")).unwrap();
    fs::write(
        root.join("node_modules/dayjs/package.json"),
        r#"{"name":"dayjs","version":"1.0.0"}"#,
    )
    .unwrap();
    let meta_dir = tmp.path().join("meta");
    let scratch_tmp = tmp.path().join("tmp");
    fs::create_dir_all(&scratch_tmp).unwrap();
    let mut command = Command::new(zfb_binary!());
    command
        .arg("build")
        .current_dir(&root)
        .env("ZFB_DEBUG_ISLANDS_METAFILE_DIR", &meta_dir);
    isolate_process_temp(&mut command, &scratch_tmp);
    let output = command.output().expect("spawn zfb build");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if !output.status.success() && is_known_skip(&combined) {
        return;
    }
    assert!(output.status.success(), "{combined}");
    assert_client_script_emitted(&root, "widened");
    let runtimes: std::collections::BTreeSet<String> = fs::read_dir(&meta_dir)
        .unwrap()
        .filter_map(Result::ok)
        .flat_map(|entry| {
            let json: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(entry.path()).unwrap()).unwrap();
            json["inputs"]
                .as_object()
                .unwrap()
                .keys()
                .filter(|input| posix_metafile_key(input).ends_with("@takazudo/zfb/src/runtime.ts"))
                .cloned()
                .collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(runtimes.len(), 1, "{runtimes:?}");
}

/// Every file under `dir`, recursively.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(files_under(&path));
        } else {
            files.push(path);
        }
    }
    files
}

/// Product guarantee: a site whose pages use no islands at all ships no
/// JavaScript: no emitted `.js`/`.mjs`/`.cjs`/`.wasm` file, no `<script>` tag
/// and no `modulepreload` link. This is about a whole site without islands,
/// not about one page of a site that has some. This used to be
/// asserted only by the retired island-size lane (`no-island` fixture). It is
/// checked with the embedded packages and with `@takazudo/zfb` installed,
/// and the page imports `Island` without using it, as that fixture did.
#[test]
fn a_site_without_islands_ships_no_javascript() {
    for zfb_installed in [false, true] {
        let case = format!("zfb installed={zfb_installed}");
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("site");
        fs::create_dir_all(root.join("pages")).unwrap();
        fs::create_dir_all(root.join("components")).unwrap();
        fs::write(root.join("zfb.config.json"), r#"{ "wind": false }"#).unwrap();
        fs::write(
            root.join("components/greeting.tsx"),
            "export function Greeting(props: { name: string }) {\n  return <p id=\"greeting\">Hello {props.name}</p>;\n}\n",
        )
        .unwrap();
        fs::write(
            root.join("pages/index.tsx"),
            r#"import { Island } from "@takazudo/zfb";
import { Greeting } from "../components/greeting";
export default function Home() {
  return (
    <html lang="en">
      <head><meta charset="utf-8" /><title>No islands</title></head>
      <body><main><Greeting name="static" /></main></body>
    </html>
  );
}"#,
        )
        .unwrap();
        if zfb_installed {
            install_workspace_package(&root, "zfb");
            install_workspace_package(&root, "zfb-slugify");
        }
        let output = Command::new(zfb_binary!())
            .arg("build")
            .current_dir(&root)
            .output()
            .expect("spawn zfb build");
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        // No known-skip escape: health runs this with V8, so any failure is red.
        assert!(output.status.success(), "{case}: build failed:\n{combined}");

        let dist = root.join("dist");
        let html = fs::read_to_string(dist.join("index.html"))
            .unwrap_or_else(|e| panic!("{case}: index.html: {e}"));
        assert!(html.contains("Hello static"), "{case}: {html}");
        let files = files_under(&dist);
        let scripts: Vec<_> = files
            .iter()
            .filter(|path| {
                matches!(
                    path.extension().and_then(|ext| ext.to_str()),
                    Some("js" | "mjs" | "cjs" | "wasm")
                )
            })
            .collect();
        assert!(
            scripts.is_empty(),
            "{case}: emitted JavaScript or Wasm {scripts:?}"
        );
        for path in files
            .iter()
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("html"))
        {
            let page = fs::read_to_string(path).unwrap().to_ascii_lowercase();
            for needle in ["<script", "modulepreload"] {
                assert!(
                    !page.contains(needle),
                    "{case}: {} contains {needle}:\n{page}",
                    path.display()
                );
            }
        }
    }
}
