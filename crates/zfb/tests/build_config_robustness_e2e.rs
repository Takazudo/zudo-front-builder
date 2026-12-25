//! rob-3 (#5277): config shapes, unknown keys, missing collection folders
//! and `base` values that zfb 10.1.0 accepted silently (exit 0, no message).
//!
//! - R12: `export default Promise.resolve({...})` and `export default []`
//!   built with every default; a misspelled key such as `outDirr` was
//!   ignored; a missing collection folder was an empty collection.
//! - R10: a UTF-8 byte order mark broke JSON configs and JSON imports.
//! - R17: `base: "/../../"` copied public files above the output folder and
//!   `"/a?b#c/"` became a folder name.
//!
//! Each case runs the real `zfb build` and checks the exit code, the
//! message and, for `base`, that nothing was written outside the project.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use zfb_test_utils::zfb_binary;

fn project(root: &Path, config_name: &str, config: &str) {
    fs::create_dir_all(root.join("pages")).unwrap();
    fs::create_dir_all(root.join("public")).unwrap();
    fs::write(
        root.join("pages/index.tsx"),
        "export default function Page() {\n  return <html><body><p>home</p></body></html>;\n}\n",
    )
    .unwrap();
    fs::write(root.join("public/f.txt"), "f\n").unwrap();
    fs::write(root.join(config_name), config).unwrap();
}

fn build(root: &Path) -> Output {
    Command::new(zfb_binary!())
        .arg("build")
        .current_dir(root)
        .output()
        .expect("spawn `zfb build`")
}

fn dump(out: &Output) -> String {
    format!(
        "status={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn assert_refused(config_name: &str, config: &str, expected: &[&str]) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, config_name, config);
    let out = build(&root);
    assert!(
        !out.status.success(),
        "the config must be refused\n{}",
        dump(&out)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    for needle in expected {
        assert!(
            stderr.contains(needle),
            "expected {needle:?}\n{}",
            dump(&out)
        );
    }
    assert!(
        !tmp.path().join("f.txt").exists(),
        "nothing may be written outside the project"
    );
}

fn assert_warned(config: &str, expected: &[&str]) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, "zfb.config.json", config);
    let out = build(&root);
    assert!(
        out.status.success(),
        "a warning must not fail the build\n{}",
        dump(&out)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    for needle in expected {
        assert!(
            stderr.contains(needle),
            "expected {needle:?}\n{}",
            dump(&out)
        );
    }
}

#[test]
fn a_promise_default_export_is_refused() {
    assert_refused(
        "zfb.config.ts",
        "export default Promise.resolve({ outDir: \"zz\" });\n",
        &["the default export is a Promise", "top-level `await`"],
    );
}

#[test]
fn an_array_default_export_is_refused() {
    assert_refused("zfb.config.ts", "export default [];\n", &["plain object"]);
}

#[test]
fn an_array_json_config_is_refused() {
    assert_refused("zfb.config.json", "[]\n", &["is an array, not an object"]);
}

#[test]
fn a_misspelled_top_level_key_is_warned_about() {
    assert_warned(
        "{ \"outDirr\": \"zz\" }\n",
        &[
            "ZB035",
            "unknown config key `outDirr` is ignored; did you mean `outDir`?",
        ],
    );
}

#[test]
fn misspelled_top_level_and_markdown_keys_are_warned_about() {
    assert_warned(
        "{ \"trailingSlashh\": true, \"markdown\": { \"hardBreak\": true } }\n",
        &[
            "did you mean `trailingSlash`?",
            "did you mean `markdown.hardBreaks`?",
        ],
    );
}

#[test]
fn a_missing_collection_folder_is_warned_about() {
    assert_warned(
        "{ \"collections\": [{ \"name\": \"posts\", \"path\": \"content/posts\" }] }\n",
        &["ZB036", "collection \"posts\"", "does not exist"],
    );
}

#[test]
fn a_base_with_dot_dot_segments_is_refused() {
    assert_refused(
        "zfb.config.json",
        "{ \"base\": \"/../../\", \"copyPublicWithBase\": true }\n",
        &["contains a `.` or `..` segment", "zfb 10.1.0"],
    );
}

#[test]
fn a_base_with_query_or_fragment_is_refused() {
    assert_refused(
        "zfb.config.json",
        "{ \"base\": \"/a?b#c/\", \"copyPublicWithBase\": true }\n",
        &["contains `?` or `#`"],
    );
}

// R10: zfb 10.1.0 failed both builds below with "expected value at line 1
// column 1" because the UTF-8 byte order mark stayed in the text.

#[test]
fn a_config_json_with_a_bom_loads() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(
        &root,
        "zfb.config.json",
        "\u{feff}{ \"outDir\": \"out\" }\n",
    );
    let out = build(&root);
    assert!(out.status.success(), "{}", dump(&out));
    assert!(root.join("out/index.html").is_file(), "{}", dump(&out));
}

#[test]
fn a_json_import_with_a_bom_builds() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, "zfb.config.json", "{}\n");
    fs::write(
        root.join("pages/data.json"),
        "\u{feff}{ \"v\": \"BOM_VALUE\" }",
    )
    .unwrap();
    fs::write(
        root.join("pages/index.tsx"),
        "import data from \"./data.json\";\nexport default function Page() {\n  return <html><body><p>{data.v}</p></body></html>;\n}\n",
    )
    .unwrap();
    let out = build(&root);
    assert!(out.status.success(), "{}", dump(&out));
    let html = fs::read_to_string(root.join("dist/index.html")).unwrap();
    assert!(html.contains("BOM_VALUE"), "{html}");
}
