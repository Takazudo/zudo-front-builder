//! Integration tests for `zfb build` outdir-wipe behaviour (issue #805).
//!
//! ## What is tested
//!
//! Each test scaffolds a minimal fixture, runs `zfb build` via the real binary,
//! and asserts the wipe properties described in the issue acceptance criteria:
//!
//! 1. **Stale-file removal** — a stale asset + orphan HTML planted in `dist/`
//!    before the build are gone after the build; fresh outputs are present.
//! 2. **dist-as-symlink** — when `dist/` itself is a symlink pointing at a real
//!    directory the symlink survives the wipe and the target's contents are
//!    replaced by the fresh build.
//! 3. **Child symlink unlinked, target untouched** — a symlink planted INSIDE
//!    `dist/` pointing outside is removed as a link; its target file is not
//!    touched.
//! 4. **preBuild ordering** — a file emitted into `outdir` by a `preBuild`
//!    plugin survives the wipe and is present in the final `dist/` (the wipe
//!    runs before preBuild, so plugin-emitted files are safe).
//! 5. **Safety rejection** — passing `outdir == project_root` (or an ancestor
//!    thereof) causes `zfb build` to exit non-zero before touching the
//!    filesystem.
//! 6. **Output-directory precedence** — config-only `outDir` is honored and
//!    an explicit CLI `--outdir` wins over it.
//! 7. **Source-overlap rejection** — an outdir equal to, containing or inside
//!    `pages/`, `publicDir`, a collection path or `.git` exits non-zero and
//!    leaves the authored files in place (#5116).
//! 8. **Unrecorded outdir refusal (R1, #5275)** — zfb 10.1.0 emptied any
//!    `--outdir` / `outDir` folder, so `--outdir src` deleted every authored
//!    file with exit 0, and a sibling folder outside the project was emptied
//!    after a warning. A folder other than the default `dist/` is now emptied
//!    only when it is empty, holds only hidden files, carries zfb's record, or
//!    `--empty-outdir` is passed. The Cloudflare half is in
//!    `cloudflare_lock_e2e`.
//!
//! All tests drive the real `zfb` binary via `Command::new(zfb_binary!())` so
//! the full async `pub async fn run()` path — including the new
//! `validate_outdir_safety` + `wipe_outdir_contents` calls — is exercised.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;

use zfb_test_utils::zfb_binary;

// ---------------------------------------------------------------------------
// Fixture helpers
// ---------------------------------------------------------------------------

/// Write the minimal project fixture: `zfb.config.json` + `pages/index.tsx`
/// (no prerender export → defaults to SSG, no V8 / adapter needed).
fn write_minimal_fixture_with_config(root: &Path, config: &str) {
    fs::write(root.join("zfb.config.json"), config).unwrap();

    fs::create_dir_all(root.join("pages")).unwrap();
    fs::write(
        root.join("pages/index.tsx"),
        r#"export default function Page() {
  return (
    <html lang="en">
      <head><title>test</title></head>
      <body><p>hello</p></body>
    </html>
  );
}
"#,
    )
    .unwrap();
}

fn write_minimal_fixture(root: &Path) {
    write_minimal_fixture_with_config(
        root, r#"{ }
"#,
    );
}

/// Run `zfb build` in `root` with the supplied esbuild path.
/// Returns the output struct so callers can inspect stdout/stderr/status.
fn run_zfb_build(root: &Path) -> std::process::Output {
    Command::new(zfb_binary!())
        .arg("build")
        .current_dir(root)
        .output()
        .expect("spawn `zfb build`")
}

/// Run `zfb build` in `root` with the supplied esbuild path, also passing
/// `--outdir <outdir_arg>`.
fn run_zfb_build_with_outdir(root: &Path, outdir_arg: &str) -> std::process::Output {
    Command::new(zfb_binary!())
        .arg("build")
        .arg("--outdir")
        .arg(outdir_arg)
        .current_dir(root)
        .output()
        .expect("spawn `zfb build`")
}

fn dump(output: &std::process::Output) -> String {
    format!(
        "status={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    )
}

// ---------------------------------------------------------------------------
// Output-directory precedence regressions (#1495)
// ---------------------------------------------------------------------------

/// With no CLI override, `zfb build` writes to the configured `outDir`.
#[test]
fn config_outdir_is_used_when_cli_flag_is_absent() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_minimal_fixture_with_config(
        root,
        r#"{ "outDir": "configured-out" }
"#,
    );

    let out = run_zfb_build(root);
    assert!(
        out.status.success(),
        "build with configured outDir failed\n{}",
        dump(&out)
    );
    assert!(
        root.join("configured-out/index.html").is_file(),
        "config-only outDir must receive the build output"
    );
    assert!(
        !root.join("dist").exists(),
        "the default dist/ must not be created when config selects another outDir"
    );
}

/// An explicit CLI `--outdir` wins over a different configured `outDir`.
#[test]
fn cli_outdir_overrides_config_outdir() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_minimal_fixture_with_config(
        root,
        r#"{ "outDir": "configured-out" }
"#,
    );

    let out = run_zfb_build_with_outdir(root, "cli-out");
    assert!(
        out.status.success(),
        "build with CLI outdir override failed\n{}",
        dump(&out)
    );
    assert!(
        root.join("cli-out/index.html").is_file(),
        "CLI outdir must receive the build output"
    );
    assert!(
        !root.join("configured-out").exists(),
        "configured outDir must not be created when the CLI overrides it"
    );
}

// ---------------------------------------------------------------------------
// Test 1 — stale files are removed on rebuild
// ---------------------------------------------------------------------------

/// A stale asset and an orphan HTML page planted in `dist/` before the build
/// are gone after the build; fresh outputs are present.
#[test]
fn stale_assets_and_orphan_html_are_removed_on_rebuild() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_minimal_fixture(root);

    // First build — creates dist/.
    let out = run_zfb_build(root);
    assert!(out.status.success(), "first build failed\n{}", dump(&out));

    let dist = root.join("dist");
    assert!(dist.is_dir(), "dist/ must exist after first build");

    // Plant stale files that should not survive the next build.
    let stale_js = dist.join("assets").join("islands-old-stale.js");
    fs::create_dir_all(dist.join("assets")).unwrap();
    fs::write(&stale_js, b"// stale island bundle").unwrap();

    let orphan_html = dist.join("blog").join("dead").join("index.html");
    fs::create_dir_all(dist.join("blog").join("dead")).unwrap();
    fs::write(&orphan_html, b"<html><body>dead page</body></html>").unwrap();

    assert!(stale_js.exists(), "stale JS must exist before rebuild");
    assert!(
        orphan_html.exists(),
        "orphan HTML must exist before rebuild"
    );

    // Second build — wipe must remove the stale files.
    let out2 = run_zfb_build(root);
    assert!(
        out2.status.success(),
        "second build failed\n{}",
        dump(&out2)
    );

    assert!(
        !stale_js.exists(),
        "stale asset must be removed by wipe; found: {}",
        stale_js.display()
    );
    assert!(
        !orphan_html.exists(),
        "orphan HTML must be removed by wipe; found: {}",
        orphan_html.display()
    );

    // Fresh output must be present after the second build.
    assert!(
        dist.join("index.html").exists(),
        "dist/index.html must be emitted after clean rebuild"
    );
}

// ---------------------------------------------------------------------------
// Test 2 — dist itself as a symlink survives with fresh target contents
// ---------------------------------------------------------------------------

/// `dist/` is itself a symlink pointing at a real directory. The wipe must
/// keep the symlink intact and replace the target's contents with fresh output.
#[test]
fn dist_as_symlink_survives_with_fresh_target_contents() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_minimal_fixture(root);

    // Create the real directory and a stale file inside it.
    let real_dist = tmp.path().join("real_dist_dir");
    fs::create_dir_all(&real_dist).unwrap();
    fs::write(real_dist.join("stale.js"), b"// stale").unwrap();

    // dist/ is a symlink pointing at real_dist_dir.
    let dist_link = root.join("dist");
    symlink(&real_dist, &dist_link).unwrap();

    let out = run_zfb_build(root);
    assert!(
        out.status.success(),
        "build with dist-as-symlink failed\n{}",
        dump(&out)
    );

    // The symlink must still be a symlink (not replaced by a directory).
    let meta = fs::symlink_metadata(&dist_link).expect("symlink_metadata on dist link");
    assert!(
        meta.file_type().is_symlink(),
        "dist/ symlink must survive the wipe; it was replaced"
    );

    // The stale file inside the real directory must be gone.
    assert!(
        !real_dist.join("stale.js").exists(),
        "stale.js inside the symlink target must be removed"
    );

    // Fresh output must be present inside the real directory.
    assert!(
        real_dist.join("index.html").exists(),
        "real_dist/index.html must be emitted into the symlink target"
    );
}

// ---------------------------------------------------------------------------
// Test 3 — child symlink inside dist is removed; target untouched
// ---------------------------------------------------------------------------

/// A symlink planted inside `dist/` pointing outside must be unlinked by the
/// wipe. Its target file must remain untouched.
#[test]
fn child_symlink_in_dist_is_unlinked_target_untouched() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_minimal_fixture(root);

    // First build — creates dist/.
    let out = run_zfb_build(root);
    assert!(out.status.success(), "first build failed\n{}", dump(&out));

    let dist = root.join("dist");

    // Plant a symlink inside dist pointing at an external file.
    let external_target = tmp.path().join("external.txt");
    fs::write(&external_target, b"keep me intact").unwrap();
    let child_link = dist.join("external-link.txt");
    symlink(&external_target, &child_link).unwrap();

    // Second build — the wipe must remove the link, not follow it.
    let out2 = run_zfb_build(root);
    assert!(
        out2.status.success(),
        "second build failed\n{}",
        dump(&out2)
    );

    assert!(
        !child_link.exists(),
        "child symlink inside dist must be removed by the wipe"
    );
    assert!(
        // Check with symlink_metadata: link itself must not exist.
        fs::symlink_metadata(&child_link).is_err(),
        "child symlink entry must not exist (not even as a dangling link) after wipe"
    );
    assert!(
        external_target.exists(),
        "external target of the removed symlink must be untouched"
    );
    assert_eq!(
        fs::read_to_string(&external_target).unwrap(),
        "keep me intact",
        "content of the external target must be unmodified"
    );
}

// ---------------------------------------------------------------------------
// Test 4 — preBuild plugin-emitted file survives the wipe (ordering check)
// ---------------------------------------------------------------------------

/// A file emitted into `outdir` by a `preBuild` plugin must be present in the
/// final `dist/` after the build. This verifies that the wipe runs BEFORE
/// `preBuild`, not after (see build.rs ordering comment for zfb#805).
#[test]
fn prebuild_plugin_emitted_file_survives_wipe() {
    if Command::new("node")
        .arg("--version")
        .output()
        .map(|o| !o.status.success())
        .unwrap_or(true)
    {
        eprintln!("[build_cleans_outdir] node not on PATH; skipping preBuild ordering test.");
        return;
    }

    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();

    // Write a plugin that emits a sentinel file into outDir during preBuild.
    let plugin_path = root.join("prebuild-marker-plugin.mjs");
    fs::write(
        &plugin_path,
        r#"import { writeFileSync, mkdirSync } from "node:fs";
export default {
  name: "prebuild-marker-plugin",
  preBuild(ctx) {
    mkdirSync(ctx.outDir, { recursive: true });
    writeFileSync(ctx.outDir + "/prebuild-marker.txt", "emitted-by-prebuild");
  },
};
"#,
    )
    .unwrap();

    // Config referencing the local plugin by relative path.
    fs::write(
        root.join("zfb.config.json"),
        r#"{ "plugins": [{ "name": "./prebuild-marker-plugin.mjs" }] }
"#,
    )
    .unwrap();

    fs::create_dir_all(root.join("pages")).unwrap();
    fs::write(
        root.join("pages/index.tsx"),
        r#"export default function Page() {
  return (
    <html lang="en">
      <head><title>test</title></head>
      <body><p>hello</p></body>
    </html>
  );
}
"#,
    )
    .unwrap();

    let out = run_zfb_build(root);
    assert!(
        out.status.success(),
        "build with preBuild plugin failed\n{}",
        dump(&out)
    );

    let dist = root.join("dist");
    let marker = dist.join("prebuild-marker.txt");
    assert!(
        marker.exists(),
        "preBuild-emitted file must survive the wipe and be present in dist/; \
         if missing the wipe runs AFTER preBuild (ordering regression).\n\
         dist/ contents: {:#?}",
        fs::read_dir(&dist)
            .ok()
            .map(|rd| rd.flatten().map(|e| e.path()).collect::<Vec<_>>())
    );
    assert_eq!(
        fs::read_to_string(&marker).unwrap(),
        "emitted-by-prebuild",
        "preBuild marker content must be as written by the plugin"
    );
}

// ---------------------------------------------------------------------------
// Test 5 — outdir == project root is rejected before any deletion
// ---------------------------------------------------------------------------

/// Passing `--outdir .` (i.e. the project root) must cause `zfb build` to
/// exit non-zero before touching anything. A canary file planted at the root
/// must still be present.
#[test]
fn outdir_equal_to_project_root_is_rejected() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_minimal_fixture(root);

    // Plant a canary file that must survive (no deletion must occur).
    let canary = root.join("canary.txt");
    fs::write(&canary, b"do not delete").unwrap();

    // `--outdir .` resolves to the project root — must be rejected.
    let out = run_zfb_build_with_outdir(root, ".");
    assert!(
        !out.status.success(),
        "`zfb build --outdir .` must exit non-zero; got success\n{}",
        dump(&out)
    );

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("project root or an ancestor") || stderr.contains("outdir safety"),
        "expected a safety-rejection message in stderr; got:\n{stderr}"
    );

    // Canary must be intact — no deletion occurred.
    assert!(
        canary.exists(),
        "canary.txt must not be deleted when the safety check fires"
    );
}

// ---------------------------------------------------------------------------
// Test 6 — outdir as ancestor of project root is rejected
// ---------------------------------------------------------------------------

/// Passing `--outdir ..` (parent of the project root) must be rejected with a
/// clear error. Uses a nested directory so the ancestor check fires cleanly.
#[test]
fn outdir_as_ancestor_of_project_root_is_rejected() {
    let tmp = tempfile::tempdir().expect("tempdir");
    // project root is nested one level down so `..` is a real existing ancestor.
    let root = tmp.path().join("project");
    fs::create_dir_all(&root).unwrap();
    write_minimal_fixture(&root);

    // Plant a canary at the ancestor level that must survive.
    let canary = tmp.path().join("canary-ancestor.txt");
    fs::write(&canary, b"ancestor-level do not delete").unwrap();

    // `--outdir ..` resolves to the parent of the project root — must be rejected.
    let out = run_zfb_build_with_outdir(&root, "..");
    assert!(
        !out.status.success(),
        "`zfb build --outdir ..` must exit non-zero; got success\n{}",
        dump(&out)
    );

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("project root or an ancestor") || stderr.contains("outdir safety"),
        "expected a safety-rejection message in stderr; got:\n{stderr}"
    );

    // Canary must be intact — no deletion occurred.
    assert!(
        canary.exists(),
        "canary-ancestor.txt must not be deleted when the safety check fires"
    );
}

// ---------------------------------------------------------------------------
// Test 7 — outdir overlapping an authored source directory is rejected (#5116)
// ---------------------------------------------------------------------------

/// Run `zfb build --outdir <outdir_arg>` against a fixture that also has a
/// `public/` file and a `content/blog` collection, and assert the build exits
/// non-zero and every authored file survives.
fn assert_source_outdir_rejected(outdir_arg: &str) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_minimal_fixture_with_config(
        root,
        r#"{ "collections": [{ "name": "blog", "path": "content/blog" }] }
"#,
    );
    fs::create_dir_all(root.join("public")).unwrap();
    fs::write(root.join("public/robots.txt"), b"User-agent: *\n").unwrap();
    fs::create_dir_all(root.join("content/blog")).unwrap();
    fs::write(
        root.join("content/blog/hello.md"),
        b"---\ntitle: Hello\n---\n\nbody\n",
    )
    .unwrap();

    let out = run_zfb_build_with_outdir(root, outdir_arg);
    assert!(
        !out.status.success(),
        "`zfb build --outdir {outdir_arg}` must exit non-zero; got success\n{}",
        dump(&out)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("authored source directory"),
        "expected a source-overlap rejection message in stderr; got:\n{stderr}"
    );
    for authored in [
        "public/robots.txt",
        "pages/index.tsx",
        "content/blog/hello.md",
    ] {
        assert!(
            root.join(authored).is_file(),
            "{authored} must survive `zfb build --outdir {outdir_arg}`\n{}",
            dump(&out)
        );
    }
}

#[test]
fn outdir_equal_to_public_dir_is_rejected() {
    assert_source_outdir_rejected("public");
}

#[test]
fn outdir_equal_to_pages_dir_is_rejected() {
    assert_source_outdir_rejected("pages");
}

#[test]
fn outdir_equal_to_collection_dir_is_rejected() {
    assert_source_outdir_rejected("content/blog");
}

#[test]
fn outdir_containing_a_collection_dir_is_rejected() {
    assert_source_outdir_rejected("content");
}

#[test]
fn outdir_inside_public_dir_is_rejected() {
    assert_source_outdir_rejected("public/build");
}

// ---------------------------------------------------------------------------
// Test 8 — an output folder zfb did not write is never emptied (R1, #5275)
// ---------------------------------------------------------------------------

fn run_zfb_build_args(root: &Path, args: &[&str]) -> std::process::Output {
    Command::new(zfb_binary!())
        .arg("build")
        .args(args)
        .current_dir(root)
        .output()
        .expect("spawn `zfb build`")
}

fn assert_refused(out: &std::process::Output, shown: &str) {
    assert!(
        !out.status.success(),
        "the build must stop before emptying `{shown}`\n{}",
        dump(out)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(&format!("`{shown}`")) && stderr.contains("--empty-outdir"),
        "the error must name the folder and `--empty-outdir`\n{}",
        dump(out)
    );
}

#[test]
fn an_authored_src_folder_is_refused_and_kept() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_minimal_fixture(root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/keep.ts"), "export const a = 1;\n").unwrap();

    let out = run_zfb_build_with_outdir(root, "src");
    assert_refused(&out, "src");
    assert_eq!(
        fs::read_to_string(root.join("src/keep.ts")).unwrap(),
        "export const a = 1;\n"
    );
    assert!(!root.join("src/index.html").exists(), "{}", dump(&out));
}

#[test]
fn an_unrecorded_sibling_folder_is_refused_and_kept() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("project");
    fs::create_dir_all(&root).unwrap();
    write_minimal_fixture(&root);
    let sibling = tmp.path().join("sib");
    fs::create_dir_all(&sibling).unwrap();
    fs::write(sibling.join("notes.txt"), "mine").unwrap();

    let out = run_zfb_build_with_outdir(&root, "../sib");
    assert!(!out.status.success(), "{}", dump(&out));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--empty-outdir"), "{}", dump(&out));
    assert_eq!(
        fs::read_to_string(sibling.join("notes.txt")).unwrap(),
        "mine"
    );
}

#[test]
fn a_symlink_to_an_authored_folder_is_refused_and_kept() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("project");
    fs::create_dir_all(&root).unwrap();
    write_minimal_fixture(&root);
    let notes = tmp.path().join("notes");
    fs::create_dir_all(&notes).unwrap();
    fs::write(notes.join("todo.md"), "keep").unwrap();
    symlink(&notes, root.join("out")).unwrap();

    let out = run_zfb_build_with_outdir(&root, "out");
    assert_refused(&out, "out");
    assert_eq!(fs::read_to_string(notes.join("todo.md")).unwrap(), "keep");
}

#[test]
fn a_folder_with_only_a_gitkeep_is_accepted() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_minimal_fixture(root);
    fs::create_dir_all(root.join("out")).unwrap();
    fs::write(root.join("out/.gitkeep"), "").unwrap();

    let out = run_zfb_build_with_outdir(root, "out");
    assert!(out.status.success(), "{}", dump(&out));
    assert!(root.join("out/index.html").is_file(), "{}", dump(&out));
}

#[test]
fn empty_outdir_flag_allows_it_once_and_the_record_keeps_it_allowed() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_minimal_fixture(root);
    fs::create_dir_all(root.join("site")).unwrap();
    fs::write(root.join("site/old.html"), "old").unwrap();

    let out = run_zfb_build_args(root, &["--outdir", "site", "--empty-outdir"]);
    assert!(out.status.success(), "{}", dump(&out));
    assert!(!root.join("site/old.html").exists(), "{}", dump(&out));
    assert!(root.join("site/index.html").is_file(), "{}", dump(&out));

    fs::write(root.join("site/stale.html"), "stale").unwrap();
    let out = run_zfb_build_with_outdir(root, "site");
    assert!(out.status.success(), "{}", dump(&out));
    assert!(!root.join("site/stale.html").exists(), "{}", dump(&out));
}

/// The record is written before the wipe, so a build that fails after it
/// does not lock the user out of their own output folder.
#[test]
fn its_own_folder_is_still_cleaned_after_a_failed_build() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_minimal_fixture(root);
    let good = fs::read_to_string(root.join("pages/index.tsx")).unwrap();

    let out = run_zfb_build_with_outdir(root, "out");
    assert!(out.status.success(), "first build failed\n{}", dump(&out));

    fs::write(
        root.join("pages/index.tsx"),
        "export default function Page() {\n  throw new Error(\"render boom\");\n}\n",
    )
    .unwrap();
    let out = run_zfb_build_with_outdir(root, "out");
    assert!(
        !out.status.success(),
        "the broken page must fail\n{}",
        dump(&out)
    );

    // Whatever the failed build left, plus a stray file, is still zfb's.
    fs::create_dir_all(root.join("out")).unwrap();
    fs::write(root.join("out/stray.html"), "stray").unwrap();
    fs::write(root.join("pages/index.tsx"), good).unwrap();
    let out = run_zfb_build_with_outdir(root, "out");
    assert!(
        out.status.success(),
        "rebuild after a failure\n{}",
        dump(&out)
    );
    assert!(!root.join("out/stray.html").exists(), "{}", dump(&out));
}

#[test]
fn an_unmarked_default_dist_is_still_cleaned() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_minimal_fixture(root);
    fs::create_dir_all(root.join("dist")).unwrap();
    fs::write(root.join("dist/unmarked.txt"), "x").unwrap();

    let out = run_zfb_build(root);
    assert!(out.status.success(), "{}", dump(&out));
    assert!(!root.join("dist/unmarked.txt").exists(), "{}", dump(&out));
    assert!(root.join("dist/index.html").is_file(), "{}", dump(&out));
}
