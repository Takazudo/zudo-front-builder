//! Integration coverage for optional production HTML minification.
//!
//! This drives the real `zfb build` binary against a small fixture so the
//! config/CLI decision, production post-processing order, passthrough skips,
//! non-HTML skips, and `postBuild` observation all run through the same path a
//! consumer project uses.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use zfb_test_utils::zfb_binary;

fn node_available() -> bool {
    Command::new("node")
        .arg("--version")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

fn is_known_skip(combined: &str) -> bool {
    combined.contains("direct-v8 = off") || combined.contains("no esbuild")
}

fn run_zfb_build(root: &Path, extra_args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(zfb_binary!());
    cmd.arg("build").args(extra_args).current_dir(root);
    cmd.output().expect("spawn `zfb build`")
}

fn assert_build_success_or_skip(output: std::process::Output, label: &str) -> Option<()> {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = format!("{stdout}{stderr}");
    if !output.status.success() && is_known_skip(&combined) {
        eprintln!(
            "[html_minify_build::{label}] known-skip indicator; skipping.\nstdout: {stdout}\nstderr: {stderr}"
        );
        return None;
    }
    assert!(
        output.status.success(),
        "[html_minify_build::{label}] expected `zfb build` to succeed; status={:?}\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}",
        output.status,
    );
    Some(())
}

fn write_fixture(root: &Path) {
    fs::write(
        root.join("zfb.config.json"),
        r#"{
  "base": "/site/",
  "minifyHtml": true,
  "plugins": [{ "name": "./postbuild-observer.mjs" }]
}
"#,
    )
    .unwrap();

    fs::write(
        root.join("postbuild-observer.mjs"),
        r#"import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

export default {
  name: "postbuild-observer",
  postBuild(ctx) {
    const html = readFileSync(join(ctx.outDir, "index.html"), "utf8");
    writeFileSync(
      join(ctx.outDir, "postbuild-observed.txt"),
      [
        html.includes("\n  <section") ? "pretty" : "minified",
        html.includes("<!-- keep comment -->") ? "comment-preserved" : "comment-missing",
        html.includes("/site/about") ? "base-link-present" : "base-link-missing",
      ].join("\n"),
    );
  },
};
"#,
    )
    .unwrap();

    fs::create_dir_all(root.join("pages")).unwrap();
    fs::create_dir_all(root.join("components")).unwrap();
    fs::write(
        root.join("components/Counter.tsx"),
        "'use client';\nexport function Counter() { return <span>Counter</span>; }\n",
    )
    .unwrap();
    fs::write(
        root.join("pages/index.tsx"),
        r#"import { Island } from "@takazudo/zfb";
import { Counter } from "../components/Counter";
export default function Page() {
  const html = `
  <section class="hero">
    <!-- keep comment -->
    <p>  Hello    world  </p>
    <a href="/about" data-test-marker="kept">About</a>
  </section>
`;
  return (
    <html lang="en">
      <head><title>HTML minify fixture</title></head>
      <body><div rawHtml={html} /><p>Privacy &amp; Security</p><iframe sandbox="" src="/x.html" title="t"></iframe><Island><Counter /></Island></body>
    </html>
  );
}
"#,
    )
    .unwrap();

    fs::write(
        root.join("pages/raw.html"),
        r#"---
title: Raw
---
<html>
  <body>
    <!-- raw keep -->
    <a href="/plain">Plain</a>
  </body>
</html>
"#,
    )
    .unwrap();

    fs::write(
        root.join("pages/feed.xml.tsx"),
        r#"export const contentType = "application/xml";

export default function Feed(): string {
  return `<?xml version="1.0" encoding="UTF-8"?>
<feed>
  <!-- xml keep -->
  <title>  Feed   Title  </title>
</feed>
`;
}
"#,
    )
    .unwrap();

    fs::create_dir_all(root.join("styles")).unwrap();
    fs::write(root.join("styles/global.css"), "body { color: red; }\n").unwrap();
}

#[test]
fn production_html_minification_real_build_path() {
    if !node_available() {
        eprintln!("[html_minify_build] node not on PATH; skipping postBuild fixture test.");
        return;
    }

    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_fixture(root);

    let output = run_zfb_build(root, &[]);
    let enabled_stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if assert_build_success_or_skip(output, "enabled").is_none() {
        return;
    }
    assert!(
        !enabled_stderr.contains("written unminified"),
        "no page should fall back to its original bytes:\n{enabled_stderr}",
    );

    let dist = root.join("dist");
    let index = fs::read_to_string(dist.join("index.html")).expect("read minified index");
    assert!(
        !index.contains("\n  <section"),
        "enabled minifyHtml should compact rendered HTML:\n{index}",
    );
    assert!(
        index.contains("<!-- keep comment -->"),
        "conservative preset must preserve comments:\n{index}",
    );
    assert!(
        index.contains("/site/about"),
        "link-base rewrite should run before minification:\n{index}",
    );
    assert!(
        index.contains("<p>Privacy &amp; Security</p>"),
        "minification must keep the rendered `&amp;` escape (#4650):\n{index}",
    );
    assert!(
        index.contains("data-zfb-island=Counter") || index.contains(r#"data-zfb-island="Counter""#),
        "island marker attribute should survive minification:\n{index}",
    );
    assert!(
        index.contains("<iframe sandbox "),
        "an empty `sandbox` is the strictest sandbox and must survive (#5194):\n{index}",
    );
    assert!(
        index.contains("/site/assets/styles-") && !index.contains("/site/assets/styles.css"),
        "asset URL rewrite should happen before minification:\n{index}",
    );

    let observed =
        fs::read_to_string(dist.join("postbuild-observed.txt")).expect("postBuild observer file");
    assert!(
        observed.contains("minified")
            && observed.contains("comment-preserved")
            && observed.contains("base-link-present"),
        "postBuild should observe final minified HTML; got:\n{observed}",
    );

    let raw = fs::read_to_string(dist.join("raw/index.html")).expect("read raw passthrough");
    assert!(
        raw.contains("\n  <body>") && raw.contains(r#"href="/plain""#),
        "static .html passthrough should remain verbatim:\n{raw}",
    );

    let feed = fs::read_to_string(dist.join("feed.xml")).expect("read feed.xml");
    assert!(
        feed.contains("\n  <!-- xml keep -->") && feed.contains("  Feed   Title  "),
        "non-HTML SSG output should not be HTML-minified:\n{feed}",
    );

    let output = run_zfb_build(root, &["--no-minify-html"]);
    assert_build_success_or_skip(output, "cli-disable")
        .expect("second build should only skip when first build skipped");
    let disabled = fs::read_to_string(dist.join("index.html")).expect("read disabled index");
    assert!(
        disabled.contains("\n  <section"),
        "`--no-minify-html` should override config minifyHtml:true:\n{disabled}",
    );
}

/// Markup whose attributes change what the page does when they are dropped
/// or rewritten (#5194). Raw HTML, so every row reaches the minifier exactly
/// as written.
const MEANINGFUL_ATTRIBUTES_HTML: &str = r#"
<form id="f" action="/submit" method="post" enctype="multipart/form-data">
  <input type="checkbox" name="cb" value="" checked>
  <input type="radio" name="rd" value="" checked>
  <input id="pat" name="pat" pattern="" value="abc">
  <input id="sub" type="submit" value="">
  <button id="bt" type="submit" formmethod="" formenctype="application/x-www-form-urlencoded">Go</button>
</form>
<form id="g" action="/other"><input id="outside" name="o" value="1" form=""></form>
<iframe id="sb" sandbox="" src="/frame/" title="sandboxed"></iframe>
<iframe id="sd" srcdoc="" src="/frame/" title="srcdoc"></iframe>
<iframe id="rp" referrerpolicy="no-referrer-when-downgrade" title="referrer"></iframe>
<p id="lg" lang="">x</p>
<p id="tt" title="">y</p>
<input id="cap" type="file" capture="user">
"#;

fn write_meaningful_attributes_fixture(root: &Path) {
    fs::create_dir_all(root.join("pages/frame")).unwrap();
    fs::write(
        root.join("pages/index.tsx"),
        format!(
            "export default function Page() {{\n  const html = {:?};\n  return (\n    <html lang=\"en\">\n      <head><title>Attributes</title></head>\n      <body><div rawHtml={{html}} /></body>\n    </html>\n  );\n}}\n",
            MEANINGFUL_ATTRIBUTES_HTML
        ),
    )
    .unwrap();
    fs::write(
        root.join("pages/frame/index.tsx"),
        "export default function Frame() { return <html><body><p>frame</p></body></html>; }\n",
    )
    .unwrap();
    fs::write(root.join("zfb.config.json"), r#"{ "minifyHtml": true }"#).unwrap();
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

fn preserve_dist(dist: &Path, name: &str) {
    let dest = workspace_root()
        .join("target/html-minify-chromium")
        .join(name);
    if dest.exists() {
        fs::remove_dir_all(&dest).unwrap();
    }
    for entry in walk(dist) {
        let target = dest.join(entry.strip_prefix(dist).unwrap());
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::copy(&entry, &target).unwrap();
    }
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}

/// #5194: with `minifyHtml` on, every authored attribute survives, no page
/// falls back to its original bytes, and both builds are preserved under
/// `target/html-minify-chromium/{on,off}` for the Chromium comparison in
/// `tests/html-minify-chromium/`.
#[test]
fn minify_html_keeps_meaningful_attributes_and_preserves_both_builds() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_meaningful_attributes_fixture(root);

    let output = run_zfb_build(root, &[]);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if assert_build_success_or_skip(output, "attributes-on").is_none() {
        return;
    }
    assert!(
        !stderr.contains("written unminified"),
        "no page should fall back to its original bytes:\n{stderr}",
    );
    let dist = root.join("dist");
    let on = fs::read_to_string(dist.join("index.html")).expect("read minified index");
    assert!(
        !on.contains("\n<form"),
        "minifyHtml should compact the page:\n{on}"
    );
    for kept in [
        r#"<iframe id=sb sandbox "#,
        r#" srcdoc "#,
        r#"name=cb type=checkbox value"#,
        r#"id=sub type=submit value>"#,
        " pattern ",
        " formmethod ",
        "formenctype=application/x-www-form-urlencoded",
        r#" form id=outside"#,
        " lang>",
        " title>",
        "referrerpolicy=no-referrer-when-downgrade",
        "capture=user",
        r#"type=submit>Go"#,
    ] {
        assert!(on.contains(kept), "missing {kept:?} after minifying:\n{on}");
    }
    preserve_dist(&dist, "on");

    let output = run_zfb_build(root, &["--no-minify-html"]);
    assert_build_success_or_skip(output, "attributes-off")
        .expect("second build should only skip when the first build skipped");
    preserve_dist(&dist, "off");
}
