//! `zfb css` and `zfb check` as processes, with paths spelled the platform's
//! way (#5344). Runs on every OS; Windows runs it in windows-lib-tests.yml,
//! where `\` separators and drive letters are the point.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use zfb_test_utils::zfb_binary;

fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("styles")).unwrap();
    fs::create_dir_all(root.join("pages")).unwrap();
    fs::create_dir_all(root.join("content").join("posts")).unwrap();
    fs::write(
        root.join("styles").join("main.css"),
        ".authored { color: red; }\n",
    )
    .unwrap();
    fs::write(
        root.join("pages").join("index.tsx"),
        "export default () => <p class=\"flex\">hi</p>;\n",
    )
    .unwrap();
    fs::write(
        root.join("content").join("posts").join("first.md"),
        "---\ntitle: First\n---\nHello\n",
    )
    .unwrap();
    fs::write(
        root.join("zfb.config.json"),
        r#"{"collections":[{"name":"posts","path":"content/posts","schema":{"type":"object","required":["title"],"properties":{"title":{"type":"string"}}}}]}"#,
    )
    .unwrap();
    dir
}

fn zfb(root: &Path, args: &[&std::ffi::OsStr]) -> (Output, String) {
    let out = Command::new(zfb_binary!())
        .args(args)
        .current_dir(root)
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out, all)
}

#[test]
fn css_compiles_with_native_relative_paths() {
    let dir = project();
    let input: PathBuf = ["styles", "main.css"].iter().collect();
    let output: PathBuf = ["out", "css", "site.css"].iter().collect();
    let (out, all) = zfb(
        dir.path(),
        &[
            "css".as_ref(),
            "--input".as_ref(),
            input.as_os_str(),
            "--output".as_ref(),
            output.as_os_str(),
        ],
    );
    assert!(out.status.success(), "{all}");
    let css = fs::read_to_string(dir.path().join(&output)).unwrap();
    assert!(css.contains(".authored"), "{css}");
    assert!(css.contains(".flex"), "{css}");
}

#[test]
fn css_with_an_absolute_project_root_from_another_folder() {
    let dir = project();
    let elsewhere = tempfile::tempdir().unwrap();
    let output = elsewhere.path().join("site.css");
    let (out, all) = zfb(
        elsewhere.path(),
        &[
            "css".as_ref(),
            "--project-root".as_ref(),
            dir.path().as_os_str(),
            "--input".as_ref(),
            dir.path().join("styles").join("main.css").as_os_str(),
            "--output".as_ref(),
            output.as_os_str(),
        ],
    );
    assert!(out.status.success(), "{all}");
    assert!(fs::read_to_string(&output).unwrap().contains(".flex"));
}

#[test]
fn check_validates_collections_and_reports_the_failing_file() {
    let dir = project();
    let (out, all) = zfb(dir.path(), &["check".as_ref(), "--skip-tsc".as_ref()]);
    assert!(out.status.success(), "{all}");
    assert!(all.contains("checked 1 collection"), "{all}");

    fs::write(
        dir.path().join("content").join("posts").join("broken.md"),
        "---\ndate: 2026-01-01\n---\nNo title\n",
    )
    .unwrap();
    let (out, all) = zfb(dir.path(), &["check".as_ref(), "--skip-tsc".as_ref()]);
    assert_eq!(out.status.code(), Some(1), "{all}");
    assert!(all.contains("broken.md"), "{all}");
    assert!(all.contains("title: missing required field"), "{all}");
    assert!(all.contains("1 schema violation"), "{all}");
}
