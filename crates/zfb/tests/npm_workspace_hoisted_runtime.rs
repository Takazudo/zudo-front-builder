//! Issue #5182 — `zfb build` in an npm workspace must resolve a hoisted
//! `@takazudo/zfb-runtime` after the nested project grows its own
//! `node_modules` directory.
//!
//! The repro layout:
//! - workspace root holds `@takazudo/zfb` and `@takazudo/zfb-runtime`
//! - `apps/site` is the zfb project
//! - `apps/site/node_modules/.bin` exists and does not contain the runtime
//!
//! Without that project `node_modules` folder the same site already built,
//! because the CLI fell back to the embedded runtime. The regression is the
//! partial install hiding the hoisted packages.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use zfb::render_pipeline::embedded_node_modules;
use zfb_test_utils::zfb_binary;

fn write(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create fixture parent");
    }
    fs::write(path, contents).expect("write fixture file");
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create copy destination");
    for entry in fs::read_dir(from).expect("read source directory") {
        let entry = entry.expect("read source entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("entry type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("copy file");
        }
    }
}

fn write_workspace_site(workspace: &Path) -> PathBuf {
    write(
        &workspace.join("package.json"),
        r#"{ "name": "repro", "private": true, "workspaces": ["apps/*"] }"#,
    );
    let project = workspace.join("apps/site");
    write(
        &project.join("package.json"),
        r#"{ "name": "site", "private": true, "type": "module" }"#,
    );
    write(&project.join("zfb.config.json"), "{}\n");
    write(
        &project.join("pages/index.tsx"),
        "export default function Page() {\n  return <html lang=\"en\"><head><title>x</title></head><body><p>a</p></body></html>;\n}\n",
    );
    project
}

fn install_embedded_framework(node_modules: &Path) -> tempfile::TempDir {
    let (lease, extracted) = embedded_node_modules().expect("extract embedded framework packages");
    copy_dir(&extracted, node_modules);
    lease
}

fn run_build(project: &Path) -> std::process::Output {
    Command::new(zfb_binary!())
        .arg("build")
        .current_dir(project)
        .output()
        .expect("run zfb build")
}

fn assert_build_ok(output: &std::process::Output, context: &str) {
    assert!(
        output.status.success(),
        "{context}\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn npm_workspace_build_succeeds_without_project_node_modules() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let project = write_workspace_site(tmp.path());
    let _lease = install_embedded_framework(&tmp.path().join("node_modules"));
    assert!(
        !project.join("node_modules").exists(),
        "fixture must start with no project node_modules"
    );
    assert_build_ok(
        &run_build(&project),
        "zfb build must succeed when the nested project has no node_modules",
    );
}

#[test]
fn npm_workspace_build_succeeds_with_project_node_modules_bin_only() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let project = write_workspace_site(tmp.path());
    let _lease = install_embedded_framework(&tmp.path().join("node_modules"));
    fs::create_dir_all(project.join("node_modules/.bin")).unwrap();
    assert!(
        !project.join("node_modules/@takazudo/zfb-runtime").exists(),
        "partial project install must not contain the runtime"
    );
    assert_build_ok(
        &run_build(&project),
        "zfb build must resolve hoisted @takazudo/zfb-runtime when apps/site/node_modules/.bin exists",
    );
}

#[test]
fn npm_workspace_build_succeeds_with_empty_project_node_modules() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let project = write_workspace_site(tmp.path());
    let _lease = install_embedded_framework(&tmp.path().join("node_modules"));
    fs::create_dir_all(project.join("node_modules")).unwrap();
    assert_build_ok(
        &run_build(&project),
        "zfb build must resolve hoisted packages when the project node_modules is empty",
    );
}

#[test]
fn local_runtime_takes_precedence_over_hoisted_runtime() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let project = write_workspace_site(tmp.path());
    // Hoisted copies are intentionally unusable. A successful build proves
    // the project's own install won.
    write(
        &tmp.path()
            .join("node_modules/@takazudo/zfb-runtime/package.json"),
        r#"{"name":"@takazudo/zfb-runtime","type":"module","exports":{"./server":"./missing.js"}}"#,
    );
    write(
        &tmp.path().join("node_modules/@takazudo/zfb/package.json"),
        r#"{"name":"@takazudo/zfb","type":"module","exports":{}}"#,
    );
    let _lease = install_embedded_framework(&project.join("node_modules"));
    assert_build_ok(
        &run_build(&project),
        "a local @takazudo/zfb-runtime install must take precedence over a broken hoisted copy",
    );
}
