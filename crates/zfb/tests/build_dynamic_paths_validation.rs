//! Real `zfb build` coverage for invalid `paths()` results (#5118).
//!
//! `dynamic-routes.mdx` promises that a `paths()` entry missing a required
//! param is a build error. Before #5118 an entry the resolver rejected (a
//! missing param, or two entries resolving to the same URL) only produced
//! warning ZB023, the build exited 0 and the whole dynamic route was missing
//! from `dist/`. These tests run the real binary over a literal `paths()`
//! (resolved statically in Phase 1) and a computed one (evaluated by the
//! embedded V8 host in Phase 2) and assert a non-zero exit naming the cause.
//! The same holds for a computed `paths()` that throws, rejects, returns a
//! non-array or is not a function (R6, #5276).
//!
//! It also carries the #5162 build-output coverage for page filenames with
//! reserved punctuation: each page must land at its decoded
//! `dist/` path with its own body, with no `render failed ... 404`.
//!
//! Registered in `.config/nextest.toml`'s `e2e-heavy-unlocked` group: each
//! test spawns a real `zfb build` (V8 + native bundler) without the
//! cross-binary flock.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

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

// R6 (#5276): a `paths()` that ran and failed only produced warning ZB023
// in zfb 10.1.0, the build exited 0 and the route's pages were missing. Each
// case now fails the build with the route, the page and the cause.

fn assert_runtime_paths_failure(paths_body: &str, cause: &str) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_project(root, &page_with_paths(paths_body));
    let out = build(root);
    assert!(
        !out.status.success(),
        "a failed paths() must fail the build\n{}",
        dump(&out)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    for expected in ["route `/:slug` has no pages", "pages/[slug].tsx", cause] {
        assert!(
            stderr.contains(expected),
            "expected {expected:?} in stderr\n{}",
            dump(&out)
        );
    }
    // The note names 10.1.0's ZB023; the warning itself must be gone.
    assert!(!stderr.contains("zfb warn: ZB023"), "{}", dump(&out));
}

#[test]
fn a_paths_that_throws_fails_the_build() {
    assert_runtime_paths_failure(
        r#"export function paths() {
  throw new Error("CMS down");
}"#,
        "paths() threw: CMS down",
    );
}

#[test]
fn a_paths_that_rejects_fails_the_build() {
    assert_runtime_paths_failure(
        r#"export async function paths() {
  throw new Error("CMS down");
}"#,
        "paths() threw: CMS down",
    );
}

#[test]
fn a_paths_that_returns_undefined_fails_the_build() {
    assert_runtime_paths_failure(
        r#"export function paths() {
  return undefined;
}"#,
        "paths() returned undefined",
    );
}

#[test]
fn an_exported_paths_array_fails_the_build() {
    assert_runtime_paths_failure(
        r#"export const paths = [{ params: { slug: "a" } }];"#,
        "it must be a function",
    );
}

#[test]
fn bigint_props_fail_the_build() {
    assert_runtime_paths_failure(
        r#"export async function paths() {
  return [{ params: { slug: "a" }, props: { n: 1n } }];
}"#,
        "cannot be serialized",
    );
}

#[test]
fn a_misspelled_collection_fails_the_build() {
    assert_runtime_paths_failure(
        r#"export async function paths(ctx) {
  const entries = await ctx.content.list("postz");
  return entries.map((entry) => ({ params: { slug: entry.slug } }));
}"#,
        "postz",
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

fn marker_page(marker: &str) -> String {
    format!(
        r#"export default function Page() {{
  return (
    <html lang="en">
      <head><title>{marker}</title></head>
      <body><p>{marker}</p></body>
    </html>
  );
}}
"#
    )
}

fn assert_build_output(root: &Path, out: &Output, expected: &[(&str, &str)]) {
    assert!(out.status.success(), "{}", dump(out));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("render failed"),
        "no page may fail to render\n{}",
        dump(out)
    );
    for (dir, marker) in expected {
        let file = root.join("dist").join(dir).join("index.html");
        let html = fs::read_to_string(&file)
            .unwrap_or_else(|e| panic!("{}: {e}\n{}", file.display(), dump(out)));
        assert!(html.contains(marker), "{}: {html}", file.display());
    }
}

/// #5162 / #5154: `+`, `,` and `+` after a space in a static filename, a
/// dynamic `paths()` slug with `+`, and non-ASCII / space controls all build
/// to their decoded names.
#[test]
fn reserved_punctuation_pages_build_to_decoded_output_paths() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_project(
        root,
        &page_with_paths(
            r#"export function paths() {
  return [{ params: { slug: "unused" } }];
}"#,
        ),
    );
    fs::remove_file(root.join("pages/[slug].tsx")).unwrap();
    fs::create_dir_all(root.join("pages/blog")).unwrap();
    fs::write(
        root.join("pages/blog/[slug].tsx"),
        page_with_paths(
            r#"export function paths() {
  return [{ params: { slug: "x+y" } }];
}"#,
        ),
    )
    .unwrap();
    for (file, marker) in [
        ("a+b.tsx", "page-plus"),
        ("a,b.tsx", "page-comma"),
        ("a b+.tsx", "page-space-plus"),
        ("café.tsx", "page-cafe"),
        ("日本語.tsx", "page-nihongo"),
        ("hello world.tsx", "page-hello-world"),
    ] {
        fs::write(root.join("pages").join(file), marker_page(marker)).unwrap();
    }

    let out = build(root);
    assert_build_output(
        root,
        &out,
        &[
            ("a+b", "page-plus"),
            ("a,b", "page-comma"),
            ("a b+", "page-space-plus"),
            ("café", "page-cafe"),
            ("日本語", "page-nihongo"),
            ("hello world", "page-hello-world"),
            ("blog/x+y", "post-x+y"),
        ],
    );
    for encoded in ["a%2Bb", "caf%C3%A9", "hello%20world", "blog/x%2By"] {
        assert!(
            !root.join("dist").join(encoded).exists(),
            "no encoded duplicate dist/{encoded}"
        );
    }
}

/// #5162: `{` and `}` match literally once canonically
/// encoded, so they build like any other punctuation.
#[test]
fn brace_pages_build_to_decoded_output_paths() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_project(
        root,
        &page_with_paths(
            r#"export function paths() {
  return [{ params: { slug: "unused" } }];
}"#,
        ),
    );
    fs::write(
        root.join("pages").join("a{b}.tsx"),
        marker_page("page-braces"),
    )
    .unwrap();

    let out = build(root);
    assert_build_output(root, &out, &[("a{b}", "page-braces")]);
}

/// #5162: a static segment that would be read as route syntax fails the
/// build naming the file and the character, instead of a render 404.
#[cfg(not(windows))]
#[test]
fn route_syntax_in_a_static_filename_fails_the_build_naming_file_and_char() {
    for (file, ch) in [(":id.tsx", "':'"), ("a*b.tsx", "'*'"), ("ab?.tsx", "'?'")] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        write_project(
            root,
            &page_with_paths(
                r#"export function paths() {
  return [{ params: { slug: "x" } }];
}"#,
            ),
        );
        fs::write(root.join("pages").join(file), marker_page("never")).unwrap();
        let out = build(root);
        assert!(!out.status.success(), "{file}: {}", dump(&out));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(file) && stderr.contains(ch),
            "{file}: expected the file and {ch} in stderr\n{}",
            dump(&out)
        );
    }
}

/// #5154: a `paths()` value is decoded exactly once on disk, so a literal
/// percent and an encoded-looking value keep their text, and a rebuild over
/// an old 9.x tree leaves no encoded directory behind.
#[test]
fn paths_values_build_to_decoded_names_and_rebuild_drops_encoded_dirs() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_project(
        root,
        &page_with_paths(
            r#"export function paths() {
  return [
    { params: { slug: "%41" } },
    { params: { slug: "%E6%97%A5" } },
    { params: { slug: "東京" } },
    { params: { slug: "a b" } },
    { params: { slug: "x;y=z@w" } },
  ];
}"#,
        ),
    );
    let stale = root.join("dist/%E6%9D%B1%E4%BA%AC");
    fs::create_dir_all(&stale).unwrap();
    fs::write(stale.join("index.html"), "stale 9.x output").unwrap();

    let out = build(root);
    assert_build_output(
        root,
        &out,
        &[
            ("%41", "post-%41"),
            ("%E6%97%A5", "post-%E6%97%A5"),
            ("東京", "post-東京"),
            ("a b", "post-a b"),
            ("x;y=z@w", "post-x;y=z@w"),
        ],
    );
    assert!(!stale.exists(), "the build wipes the old encoded directory");
    let manifest = fs::read_to_string(root.join("dist/__zfb/routes.json")).unwrap();
    for needle in [
        r#""url": "/%2541""#,
        r#""output": "%41/index.html""#,
        r#""url": "/%E6%9D%B1%E4%BA%AC""#,
        r#""output": "東京/index.html""#,
    ] {
        assert!(manifest.contains(needle), "{needle} in {manifest}");
    }
}

/// #5154: a static page's manifest entry uses the canonical URL like a
/// paths() route, and its output is the decoded path on disk.
#[test]
fn static_page_manifest_entry_uses_encoded_url_and_decoded_output() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_project(
        root,
        &page_with_paths(
            r#"export function paths() {
  return [{ params: { slug: "x" } }];
}"#,
        ),
    );
    fs::write(root.join("pages/café.tsx"), marker_page("page-cafe")).unwrap();
    let out = build(root);
    assert_build_output(root, &out, &[("café", "page-cafe")]);
    let manifest = fs::read_to_string(root.join("dist/__zfb/routes.json")).unwrap();
    assert!(
        manifest.contains(r#""url": "/caf%C3%A9""#)
            && manifest.contains(r#""output": "café/index.html""#),
        "{manifest}"
    );
}

/// #5154: a decoded value that cannot be a file name fails the build before
/// anything is written, naming the route.
#[test]
fn unsafe_decoded_paths_values_fail_the_build() {
    for (slug, reason) in [
        (r#""a\\b""#, "path separator"),
        (r#""ab""#, "control character"),
    ] {
        assert_build_fails_with(
            &format!(
                "export function paths() {{\n  return [{{ params: {{ slug: {slug} }} }}];\n}}"
            ),
            reason,
        );
    }
}

/// #5154: two output paths that differ only by case or Unicode
/// normalization collide on APFS/NTFS, so the build fails on every host,
/// naming both sources. Linux can hold both source files to prove it.
#[cfg(target_os = "linux")]
#[test]
fn case_and_normalization_collisions_fail_the_build() {
    for (a, b, values) in [
        ("About.tsx", "about.tsx", None),
        ("caf\u{e9}.tsx", "cafe\u{301}.tsx", None),
        ("slug Tokyo", "slug tokyo", Some(r#"["Tokyo", "tokyo"]"#)),
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        let paths_body = match values {
            Some(list) => format!(
                "export function paths() {{\n  return {list}.map((slug) => ({{ params: {{ slug }} }}));\n}}"
            ),
            None => "export function paths() {\n  return [{ params: { slug: \"x\" } }];\n}".to_string(),
        };
        write_project(root, &page_with_paths(&paths_body));
        if values.is_none() {
            fs::write(root.join("pages").join(a), marker_page("one")).unwrap();
            fs::write(root.join("pages").join(b), marker_page("two")).unwrap();
        }
        let out = build(root);
        assert!(
            !out.status.success(),
            "{a}/{b} must collide\n{}",
            dump(&out)
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("output-path collision"),
            "{a}/{b}: expected a collision diagnostic\n{}",
            dump(&out)
        );
    }
}

/// #5154: a route and a differently spelled `public/` file that would be the
/// same file on APFS/NTFS fail the build, naming the public file.
#[cfg(target_os = "linux")]
#[test]
fn route_vs_public_file_collision_fails_the_build() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_project(
        root,
        &page_with_paths(
            r#"export function paths() {
  return [{ params: { slug: "x" } }];
}"#,
        ),
    );
    fs::write(root.join("pages/café.tsx"), marker_page("page-cafe")).unwrap();
    fs::create_dir_all(root.join("public/CAFÉ")).unwrap();
    fs::write(root.join("public/CAFÉ/index.html"), "public copy").unwrap();
    let out = build(root);
    assert!(!out.status.success(), "{}", dump(&out));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("output-path collision") && stderr.contains("public file"),
        "{}",
        dump(&out)
    );
}

// R2 / R15 (#5276): in zfb 10.1.0 a page or a `paths()` that never finished
// held `zfb build` forever. Each run below is bounded, so a regression fails
// here instead of hanging the suite.

const HANG_BOUND: Duration = Duration::from_secs(90);

fn build_bounded(
    root: &Path,
    envs: &[(&str, &str)],
) -> (std::process::ExitStatus, String, Duration) {
    let stdout_path = root.join("zfb-stdout.log");
    let stderr_path = root.join("zfb-stderr.log");
    let mut cmd = Command::new(zfb_binary!());
    cmd.arg("build").current_dir(root);
    for (key, value) in envs {
        cmd.env(key, value);
    }
    let started = Instant::now();
    let mut guard = process_guard::ProcessTreeSpawner::new()
        .stdout(fs::File::create(&stdout_path).unwrap())
        .stderr(fs::File::create(&stderr_path).unwrap())
        .spawn(&mut cmd)
        .expect("spawn `zfb build`");
    let status = guard
        .wait_timeout(HANG_BOUND)
        .expect("wait for `zfb build`");
    let elapsed = started.elapsed();
    let log = format!(
        "--- stdout ---\n{}\n--- stderr ---\n{}",
        fs::read_to_string(&stdout_path).unwrap_or_default(),
        fs::read_to_string(&stderr_path).unwrap_or_default(),
    );
    let Some(status) = status else {
        panic!("`zfb build` was still running after {HANG_BOUND:?}\n{log}");
    };
    (status, log, elapsed)
}

fn assert_stopped(dynamic_page: &str, envs: &[(&str, &str)], expected: &[&str]) -> Duration {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_project(root, dynamic_page);
    let (status, log, elapsed) = build_bounded(root, envs);
    assert!(
        !status.success(),
        "a page that never finishes must fail the build\n{log}"
    );
    for needle in expected {
        assert!(
            log.contains(needle),
            "expected {needle:?} in the output\n{log}"
        );
    }
    elapsed
}

#[test]
fn an_endless_loop_in_paths_stops_at_the_render_timeout() {
    assert_stopped(
        &page_with_paths(
            r#"export function paths() {
  while (true) {}
}"#,
        ),
        &[("ZFB_RENDER_TIMEOUT_SECS", "2")],
        &["/:slug", "stopped after 2 s", "ZFB_RENDER_TIMEOUT_SECS"],
    );
}

#[test]
fn an_endless_loop_in_a_page_stops_at_the_render_timeout() {
    assert_stopped(
        r#"export function paths() {
  return [{ params: { slug: "a" } }];
}

export default function Post({ params }: { params: { slug: string } }) {
  while (params.slug === "a") {}
  return <p>never</p>;
}
"#,
        &[("ZFB_RENDER_TIMEOUT_SECS", "2")],
        &[
            "rendering /a (route ",
            "stopped after 2 s",
            "ZFB_RENDER_TIMEOUT_SECS",
        ],
    );
}

#[test]
fn a_paths_that_never_settles_fails_every_time() {
    let page = page_with_paths(
        r#"export function paths() {
  return new Promise(() => {});
}"#,
    );
    for run in 1..=20 {
        let elapsed = assert_stopped(&page, &[], &["/:slug", "never settles"]);
        assert!(
            elapsed < Duration::from_secs(30),
            "run {run}: a promise that can never settle must fail without waiting for the 60 s render timeout (took {elapsed:?})"
        );
    }
}

#[path = "support/native_collisions.rs"]
mod native_collisions;
#[path = "support/native_preview.rs"]
mod native_preview;
#[cfg(windows)]
#[path = "support/native_windows.rs"]
mod native_windows;
#[path = "support/process_guard.rs"]
mod process_guard;
