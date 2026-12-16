//! Real `zfb build` coverage for invalid `paths()` results (#5118).
//!
//! `dynamic-routes.mdx` promises that a `paths()` entry missing a required
//! param is a build error. Before #5118 an entry the resolver rejected (a
//! missing param, or two entries resolving to the same URL) only produced
//! warning ZB023, the build exited 0 and the whole dynamic route was missing
//! from `dist/`. These tests run the real binary over a literal `paths()`
//! (resolved statically in Phase 1) and a computed one (evaluated by the
//! embedded V8 host in Phase 2) and assert a non-zero exit naming the cause.
//!
//! Registered in `.config/nextest.toml`'s `e2e-heavy-unlocked` group: each
//! test spawns a real `zfb build` (V8 + native bundler) without the
//! cross-binary flock.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use zfb_test_utils::zfb_binary;

fn write_project(root: &Path, dynamic_page: &str) {
    fs::write(root.join("zfb.config.json"), "{ }\n").unwrap();
    fs::create_dir_all(root.join("pages")).unwrap();
    fs::write(
        root.join("pages/index.tsx"),
        r#"export default function Page() {
  return (
    <html lang="en">
      <head><title>home</title></head>
      <body><p>home</p></body>
    </html>
  );
}
"#,
    )
    .unwrap();
    fs::write(root.join("pages/[slug].tsx"), dynamic_page).unwrap();
}

fn page_with_paths(paths_body: &str) -> String {
    format!(
        r#"{paths_body}

export default function Post({{ params }}: {{ params: {{ slug: string }} }}) {{
  return (
    <html lang="en">
      <head><title>post</title></head>
      <body><p>post-{{params.slug}}</p></body>
    </html>
  );
}}
"#
    )
}

fn build(root: &Path) -> Output {
    Command::new(zfb_binary!())
        .arg("build")
        .current_dir(root)
        .output()
        .expect("spawn `zfb build`")
}

fn dump(output: &Output) -> String {
    format!(
        "status={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    )
}

fn assert_build_fails_with(paths_body: &str, expected: &str) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_project(root, &page_with_paths(paths_body));
    let out = build(root);
    assert!(
        !out.status.success(),
        "an invalid paths() result must fail the build\n{}",
        dump(&out)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(expected),
        "expected {expected:?} in stderr\n{}",
        dump(&out)
    );
}

#[test]
fn literal_paths_entry_missing_a_param_fails_the_build() {
    assert_build_fails_with(
        r#"export function paths() {
  return [{ params: { wrong: "x" } }];
}"#,
        "missing required param `slug`",
    );
}

#[test]
fn computed_paths_entry_missing_a_param_fails_the_build() {
    assert_build_fails_with(
        r#"const names = ["x"];
export function paths() {
  return names.map((name) => ({ params: { wrong: name } }));
}"#,
        "missing required param `slug`",
    );
}

#[test]
fn computed_paths_entries_resolving_to_one_url_fail_the_build() {
    assert_build_fails_with(
        r#"const slugs = ["same", "same"];
export function paths() {
  return slugs.map((slug) => ({ params: { slug } }));
}"#,
        "ambiguous",
    );
}

/// Control: a valid computed `paths()` still builds every URL.
#[test]
fn valid_computed_paths_build_every_url() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_project(
        root,
        &page_with_paths(
            r#"const slugs = ["a", "b"];
export function paths() {
  return slugs.map((slug) => ({ params: { slug } }));
}"#,
        ),
    );
    let out = build(root);
    assert!(out.status.success(), "{}", dump(&out));
    for slug in ["a", "b"] {
        let html = fs::read_to_string(root.join(format!("dist/{slug}/index.html")))
            .unwrap_or_else(|e| panic!("dist/{slug}/index.html: {e}\n{}", dump(&out)));
        assert!(html.contains(&format!("post-{slug}")), "{html}");
    }
}
