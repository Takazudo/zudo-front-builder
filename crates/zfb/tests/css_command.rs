//! Level-3 real-engine integration coverage for `zfb css` (#2600).
//!
//! The tests inspect the bytes and diagnostics from the built CLI. Fixtures
//! live below `tests/fixtures/css-*` and are copied to isolated projects before
//! each invocation. Only the build-parity case and the packed library
//! consumer (which also needs npm) use esbuild; CSS-only cases run without
//! external binaries or skip paths.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;
use zfb_test_utils::zfb_binary;

fn fixture_dir(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

fn copy_dir_recursive(source: &Path, destination: &Path) -> std::io::Result<()> {
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let source_path = entry.path();
        let destination_path = destination.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            copy_dir_recursive(&source_path, &destination_path)?;
        } else if file_type.is_file() {
            fs::copy(&source_path, &destination_path)?;
        } else {
            panic!(
                "CSS command fixture contains unsupported non-file entry {}",
                source_path.display()
            );
        }
    }
    Ok(())
}

fn copied_fixture(name: &str) -> TempDir {
    let temp = tempfile::tempdir().expect("create CSS command fixture tempdir");
    copy_dir_recursive(&fixture_dir(name), temp.path()).expect("copy CSS command fixture");
    temp
}

fn run_css(
    project_root: &Path,
    input: &str,
    output: &str,
    explicit_project_root: Option<&str>,
    sources: &[&str],
    flags: &[&str],
) -> Output {
    let mut command = Command::new(zfb_binary!());
    command
        .arg("css")
        .args(["--input", input, "--output", output])
        .current_dir(project_root);
    if let Some(root) = explicit_project_root {
        command.args(["--project-root", root]);
    }
    for source in sources {
        command.args(["--source", source]);
    }
    command.args(flags).output().expect("spawn `zfb css`")
}

fn wind_audit_fixture(config: &str, source: &str) -> TempDir {
    let temp = tempfile::tempdir().expect("create wind audit fixture tempdir");
    fs::write(temp.path().join("package.json"), "{}\n").expect("write project package.json");
    fs::write(temp.path().join("zfb.config.json"), config).expect("write zfb.config.json");
    let source_path = temp.path().join("src/a.tsx");
    fs::create_dir_all(source_path.parent().expect("source file parent"))
        .expect("create source directory");
    fs::write(source_path, source).expect("write wind audit source");
    temp
}

fn run_wind_audit(project_root: &Path, flags: &[&str]) -> Output {
    Command::new(zfb_binary!())
        .args(["wind", "audit", "--project-root"])
        .arg(project_root)
        .args(flags)
        .current_dir(project_root)
        .output()
        .expect("spawn `zfb wind audit`")
}

fn run_wind_explain(project_root: &Path, candidate: &str, flags: &[&str]) -> Output {
    Command::new(zfb_binary!())
        .args(["wind", "explain", candidate, "--project-root"])
        .arg(project_root)
        .args(flags)
        .current_dir(project_root)
        .output()
        .expect("spawn `zfb wind explain`")
}

fn process_stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn process_stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn package_export_fixture(package_name: &str, package_json: &str, specifier: &str) -> TempDir {
    let temp = tempfile::tempdir().expect("create package-export CSS fixture tempdir");
    fs::write(temp.path().join("package.json"), "{}\n").expect("write project package.json");
    let package_dir = temp.path().join("node_modules").join(package_name);
    fs::create_dir_all(package_dir.join("dist")).expect("create package CSS directory");
    fs::write(package_dir.join("package.json"), package_json)
        .expect("write package-export fixture package.json");
    fs::write(package_dir.join("dist/widget.css"), ".widget{color:red}")
        .expect("write package-export fixture CSS");
    fs::write(
        temp.path().join("entry.css"),
        format!("@import \"{specifier}\";\n"),
    )
    .expect("write package-export CSS entry");
    temp
}

fn explicit_source_exclusion_fixture() -> TempDir {
    let temp = tempfile::tempdir().expect("create explicit-source exclusion fixture tempdir");
    fs::write(temp.path().join("package.json"), "{}\n").expect("write project package.json");
    fs::write(temp.path().join("entry.css"), "").expect("write CSS entrypoint");
    for (relative, class_name) in [
        ("src/a.tsx", "grid"),
        ("dist/b.tsx", "flex"),
        ("lib/c.tsx", "block"),
        ("build/d.tsx", "hidden"),
    ] {
        let path = temp.path().join(relative);
        fs::create_dir_all(path.parent().expect("source file parent"))
            .expect("create source directory");
        fs::write(
            path,
            format!("export default () => <div className=\"{class_name}\" />;\n"),
        )
        .expect("write source file");
    }
    temp
}

fn combined_output(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn assert_success(output: &Output, context: &str) {
    assert!(
        output.status.success(),
        "{context} should succeed; status={:?}\n{}",
        output.status,
        combined_output(output)
    );
}

fn assert_failure(output: &Output, context: &str) {
    assert!(
        !output.status.success(),
        "{context} should fail; status={:?}\n{}",
        output.status,
        combined_output(output)
    );
}

fn assert_deterministic_css(bytes: &[u8], project_root: &Path) {
    let text = String::from_utf8(bytes.to_vec()).expect("wind output must be UTF-8 CSS");
    assert!(
        !text.contains("sourceMappingURL"),
        "CSS output must not carry a source map comment"
    );
    assert!(
        !bytes.contains(&b'\r'),
        "CSS output must use LF line endings only"
    );
    let project = project_root.to_string_lossy();
    assert!(
        !text.contains(project.as_ref()),
        "CSS output leaked its absolute project path: {project:?}"
    );
    assert!(
        !text.contains("/private/tmp/") && !text.contains("/var/folders/"),
        "CSS output leaked an absolute temporary path"
    );
}

fn find_build_css(root: &Path) -> PathBuf {
    let assets = root.join("dist/assets");
    let mut files = fs::read_dir(&assets)
        .unwrap_or_else(|error| panic!("read {}: {error}", assets.display()))
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().and_then(|ext| ext.to_str()) == Some("css")
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("styles-") && name.ends_with(".css"))
        })
        .collect::<Vec<_>>();
    files.sort();
    assert_eq!(
        files.len(),
        1,
        "expected exactly one hashed build stylesheet under {}; got {files:#?}",
        assets.display()
    );
    files.pop().expect("one build stylesheet")
}

#[test]
fn css_command_output_is_deterministic_and_matches_committed_golden() {
    let temp = copied_fixture("css-determinism");
    let first = run_css(
        temp.path(),
        "entry.css",
        "first.css",
        Some("."),
        &["src/index.html"],
        &["--no-auto-source"],
    );
    assert_success(&first, "first deterministic CSS run");
    let first_bytes = fs::read(temp.path().join("first.css")).expect("read first CSS output");

    let second = run_css(
        temp.path(),
        "entry.css",
        "second.css",
        Some("."),
        &["src/index.html"],
        &["--no-auto-source"],
    );
    assert_success(&second, "second deterministic CSS run");
    let second_bytes = fs::read(temp.path().join("second.css")).expect("read second CSS output");
    let golden = fs::read(temp.path().join("golden.css")).expect("read committed CSS golden");

    assert_eq!(
        first_bytes, second_bytes,
        "wind runs must be byte-identical"
    );
    assert_eq!(
        first_bytes, golden,
        "real-engine output must match the reviewed golden"
    );
    assert_deterministic_css(&first_bytes, temp.path());
}

#[test]
fn css_command_highlight_class_default_and_inline_modes() {
    let temp = copied_fixture("css-highlight");
    let default_mode = run_css(
        temp.path(),
        "entry.css",
        "default.css",
        Some("."),
        &["src/index.html"],
        &["--no-auto-source"],
    );
    assert_success(&default_mode, "config-provided class highlight mode");
    let default_css = fs::read_to_string(temp.path().join("default.css")).unwrap();
    assert!(default_css.contains("--zfb-hi-"));
    assert!(default_css.contains(".hi-kw"));

    let class_mode = run_css(
        temp.path(),
        "entry.css",
        "class.css",
        Some("."),
        &["src/index.html"],
        &["--no-auto-source", "--code-highlight-mode", "class"],
    );
    assert_success(&class_mode, "explicit class highlight mode");
    let class_css = fs::read_to_string(temp.path().join("class.css")).unwrap();
    assert!(class_css.contains("--zfb-hi-"));
    assert!(class_css.contains(".hi-kw"));

    let no_default = run_css(
        temp.path(),
        "entry.css",
        "no-default.css",
        Some("."),
        &["src/index.html"],
        &[
            "--no-auto-source",
            "--code-highlight-mode",
            "class",
            "--no-default-highlight-styles",
        ],
    );
    assert_success(&no_default, "class mode with default stylesheet disabled");
    let no_default_css = fs::read_to_string(temp.path().join("no-default.css")).unwrap();
    assert!(!no_default_css.contains("--zfb-hi-"));
    assert!(!no_default_css.contains(".hi-kw"));

    let inline_mode = run_css(
        temp.path(),
        "entry.css",
        "inline.css",
        Some("."),
        &["src/index.html"],
        &["--no-auto-source", "--code-highlight-mode", "inline"],
    );
    assert_success(&inline_mode, "explicit inline highlight mode");
    let inline_css = fs::read_to_string(temp.path().join("inline.css")).unwrap();
    assert!(!inline_css.contains("--zfb-hi-"));
    assert!(!inline_css.contains(".hi-kw"));
}

#[test]
fn css_command_explicit_sources_isolate_ambient_decoy() {
    let outer = tempfile::tempdir().expect("create explicit-source parent tempdir");
    let project = outer.path().join("project");
    copy_dir_recursive(&fixture_dir("css-explicit-source"), &project)
        .expect("copy explicit-source fixture");
    fs::create_dir_all(project.join("components")).unwrap();
    fs::write(
        project.join("components/ambient-decoy.html"),
        "<div class=\"hidden\"></div>\n",
    )
    .unwrap();

    let output = run_css(
        &project,
        "entry.css",
        "compiled.css",
        Some("."),
        &["src/allowed.html"],
        &["--no-auto-source"],
    );
    assert_success(&output, "explicit-source CSS compilation");
    let css = fs::read_to_string(project.join("compiled.css")).unwrap();
    assert!(
        css.contains(".bg-\\[\\#11aa22\\]"),
        "allowed utility missing:\n{css}"
    );
    assert!(
        !css.contains(".hidden") && !css.contains("#cc44dd"),
        "ambient utility outside the source plan leaked into CSS:\n{css}"
    );
}

#[test]
fn css_command_explicit_source_under_default_out_dir_fails() {
    let temp = explicit_source_exclusion_fixture();
    let output = run_css(
        temp.path(),
        "entry.css",
        "out.css",
        Some("."),
        &["dist/**/*.tsx"],
        &["--no-auto-source"],
    );

    assert_failure(&output, "explicit source under the default outDir");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("ZW010"), "{stderr}");
    assert!(stderr.contains("configured outDir `dist`"), "{stderr}");
    assert!(stderr.contains("dist/**/*.tsx"), "{stderr}");
    assert!(!temp.path().join("out.css").exists());
}

#[test]
fn css_command_each_explicit_source_declaration_must_keep_a_match() {
    let temp = explicit_source_exclusion_fixture();
    let output = run_css(
        temp.path(),
        "entry.css",
        "out.css",
        Some("."),
        &[
            "src/**/*.tsx",
            "dist/**/*.tsx",
            "lib/**/*.tsx",
            "build/**/*.tsx",
        ],
        &["--no-auto-source"],
    );

    assert_failure(&output, "four explicit source declarations including dist");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("ZW010"), "{stderr}");
    assert!(stderr.contains("configured outDir `dist`"), "{stderr}");
    assert!(stderr.contains("dist/**/*.tsx"), "{stderr}");
    assert!(!temp.path().join("out.css").exists());
}

#[test]
fn css_command_partial_explicit_source_exclusion_warns_and_keeps_accepted_classes() {
    let temp = explicit_source_exclusion_fixture();
    let output = run_css(
        temp.path(),
        "entry.css",
        "out.css",
        Some("."),
        &["**/*.tsx"],
        &["--no-auto-source"],
    );

    assert_success(&output, "partially excluded explicit source glob");
    let css = fs::read_to_string(temp.path().join("out.css")).expect("read CSS output");
    for selector in [".grid", ".block", ".hidden"] {
        assert!(
            css.contains(selector),
            "accepted {selector} is missing:\n{css}"
        );
    }
    assert!(!css.contains(".flex"), "excluded .flex was emitted:\n{css}");

    let stderr = String::from_utf8_lossy(&output.stderr);
    let warnings = stderr
        .lines()
        .filter(|line| line.contains("ZW010"))
        .collect::<Vec<_>>();
    assert_eq!(
        warnings.len(),
        1,
        "expected exactly one ZW010 warning:\n{stderr}"
    );
    assert!(warnings[0].contains("dist"), "{stderr}");
}

#[test]
fn css_command_wind_sources_exclude_tests_and_scan_declared_package_root() {
    let temp = tempfile::tempdir().expect("create wind sources fixture tempdir");
    fs::write(temp.path().join("package.json"), "{}\n").expect("write project package.json");
    fs::write(temp.path().join("entry.css"), "").expect("write CSS entrypoint");
    fs::write(temp.path().join(".gitignore"), "node_modules\ndist\n").expect("write .gitignore");
    fs::write(
        temp.path().join("zfb.config.json"),
        r#"{"wind":{"sources":{"exclude":["src/**/__tests__/**"],"packageRoots":["@fixture/ui"]}}}"#,
    )
    .expect("write wind sources config");
    for (relative, class_name) in [
        ("src/a.tsx", "flex"),
        ("src/__tests__/a.test.tsx", "grid"),
        ("node_modules/@fixture/ui/dist/route.js", "block"),
    ] {
        let path = temp.path().join(relative);
        fs::create_dir_all(path.parent().expect("source file parent"))
            .expect("create source directory");
        fs::write(path, format!("export const c = \"{class_name}\";\n"))
            .expect("write source file");
    }

    let output = run_css(temp.path(), "entry.css", "out.css", Some("."), &[], &[]);
    assert_success(&output, "wind.sources exclusion and package root");
    let css = fs::read_to_string(temp.path().join("out.css")).expect("read CSS output");
    assert!(css.contains(".flex"), "project utility is missing:\n{css}");
    assert!(
        css.contains(".block"),
        "package-root utility is missing:\n{css}"
    );
    assert!(
        !css.contains(".grid"),
        "excluded test utility was emitted:\n{css}"
    );

    let output = run_css(
        temp.path(),
        "entry.css",
        "out.css",
        Some("."),
        &["src/__tests__/a.test.tsx"],
        &["--no-auto-source"],
    );
    assert_failure(&output, "explicit source excluded by wind.sources");
    let stderr = process_stderr(&output);
    assert!(stderr.contains("ZW010"), "{stderr}");
    assert!(stderr.contains("src/**/__tests__/**"), "{stderr}");
}

#[test]
fn css_command_rejects_malformed_wind_source_exclusion() {
    let temp = explicit_source_exclusion_fixture();
    fs::write(
        temp.path().join("zfb.config.json"),
        r#"{"wind":{"sources":{"exclude":["src/["]}}}"#,
    )
    .expect("write malformed wind sources config");
    let output = run_css(temp.path(), "entry.css", "out.css", Some("."), &[], &[]);
    assert_failure(&output, "malformed wind.sources.exclude");
    let stderr = process_stderr(&output);
    assert!(
        stderr.contains("wind.sources.exclude[0] \"src/[\" declared by project"),
        "{stderr}"
    );
}

#[test]
fn css_command_custom_out_dir_allows_dist_as_an_explicit_source() {
    let temp = explicit_source_exclusion_fixture();
    fs::write(
        temp.path().join("zfb.config.json"),
        "{\"outDir\":\"out\"}\n",
    )
    .expect("write custom outDir config");
    let output = run_css(
        temp.path(),
        "entry.css",
        "site.css",
        Some("."),
        &["dist/**/*.tsx"],
        &["--no-auto-source"],
    );

    assert_success(&output, "dist source with custom outDir");
    let css = fs::read_to_string(temp.path().join("site.css")).expect("read CSS output");
    assert!(css.contains(".flex"), "dist utility is missing:\n{css}");
    assert!(!String::from_utf8_lossy(&output.stderr).contains("ZW010"));
}

#[test]
fn css_command_explicit_source_exclusion_runs_are_deterministic() {
    let temp = explicit_source_exclusion_fixture();
    let sources = ["src/**/*.tsx"];
    let first = run_css(
        temp.path(),
        "entry.css",
        "out.css",
        Some("."),
        &sources,
        &["--no-auto-source"],
    );
    assert_success(&first, "first explicit-source exclusion run");
    let first_bytes = fs::read(temp.path().join("out.css")).expect("read first CSS output");

    let second = run_css(
        temp.path(),
        "entry.css",
        "out.css",
        Some("."),
        &sources,
        &["--no-auto-source"],
    );
    assert_success(&second, "second explicit-source exclusion run");
    let second_bytes = fs::read(temp.path().join("out.css")).expect("read second CSS output");

    assert_eq!(
        first_bytes, second_bytes,
        "identical runs must emit identical CSS bytes"
    );
}

#[test]
fn css_command_replays_consumer_entrypoint_with_explicit_sources() {
    let temp = copied_fixture("css-consumer-replay");
    let sources = ["src/**/*.{tsx,ts,jsx,js}"];
    let first = run_css(
        temp.path(),
        "entry.css",
        "first.css",
        Some("."),
        &sources,
        &["--no-auto-source"],
    );
    assert_success(&first, "first consumer CSS replay");
    let first_bytes = fs::read(temp.path().join("first.css")).expect("read consumer CSS");
    let second = run_css(
        temp.path(),
        "entry.css",
        "second.css",
        Some("."),
        &sources,
        &["--no-auto-source"],
    );
    assert_success(&second, "second consumer CSS replay");
    let second_bytes = fs::read(temp.path().join("second.css")).expect("read consumer CSS");
    assert_eq!(
        first_bytes, second_bytes,
        "consumer wind runs must be identical"
    );
    assert_deterministic_css(&first_bytes, temp.path());

    let css = String::from_utf8(first_bytes).expect("consumer CSS output must be UTF-8");
    for (selector, declaration) in [
        (".flex", "display: flex"),
        (".grid", "display: grid"),
        (".bg-surface", "background-color: var(--zw-color-surface)"),
        (".text-fg", "color: var(--zw-color-fg)"),
        (".rounded-lg", "border-top-left-radius: var(--zw-radius-lg)"),
    ] {
        assert!(
            css.contains(selector) && css.contains(declaration),
            "consumer candidate {selector:?} with {declaration:?} missing:\n{css}"
        );
    }
    assert!(css.contains("--zfb-hi-"));
    assert!(css.contains(".hi-root") && css.contains("var(--zfb-hi-fg)"));
    for (marker, next_marker) in [
        (
            "--consumer-import-order-theme",
            "--consumer-import-order-safelist",
        ),
        (
            "--consumer-import-order-safelist",
            "--consumer-import-order-content",
        ),
        (
            "--consumer-import-order-content",
            "--consumer-import-order-page-loading",
        ),
        (
            "--consumer-import-order-page-loading",
            "--consumer-import-order-features",
        ),
    ] {
        assert!(
            css.find(marker).expect("ordered CSS marker present")
                < css.find(next_marker).expect("next marker present"),
            "package imports must preserve {marker:?} before {next_marker:?}"
        );
    }
    assert!(
        !css.contains("#d34db7"),
        "manifest decoy leaked into CSS:\n{css}"
    );
    for unresolved in ["@tailwind", "@apply", "@source", "@import"] {
        assert!(
            !css.contains(unresolved),
            "unresolved {unresolved} remained:\n{css}"
        );
    }
}

#[test]
fn css_command_missing_input_exits_nonzero() {
    let temp = copied_fixture("css-failures");
    let output = run_css(
        temp.path(),
        "missing.css",
        "compiled.css",
        Some("."),
        &[],
        &["--no-auto-source"],
    );
    assert_failure(&output, "missing CSS input");
    let diagnostics = combined_output(&output);
    assert!(
        diagnostics.contains("cannot read CSS input"),
        "{diagnostics}"
    );
    assert!(diagnostics.contains("missing.css"), "{diagnostics}");
    assert!(!temp.path().join("compiled.css").exists());
}

#[test]
fn css_command_zero_match_source_glob_exits_nonzero() {
    let temp = copied_fixture("css-failures");
    let output = run_css(
        temp.path(),
        "entry.css",
        "compiled.css",
        Some("."),
        &["src/no-match/**/*.html"],
        &["--no-auto-source"],
    );
    assert_failure(&output, "zero-match --source glob");
    let diagnostics = combined_output(&output);
    assert!(diagnostics.contains("matched zero files"), "{diagnostics}");
    assert!(diagnostics.contains("src/no-match"), "{diagnostics}");
    assert!(!temp.path().join("compiled.css").exists());
}

#[cfg(unix)]
#[test]
fn css_command_same_canonical_input_output_exits_nonzero() {
    let temp = copied_fixture("css-failures");
    std::os::unix::fs::symlink("entry.css", temp.path().join("alias.css"))
        .expect("create input/output alias");
    let output = run_css(
        temp.path(),
        "entry.css",
        "alias.css",
        Some("."),
        &["source.html"],
        &["--no-auto-source"],
    );
    assert_failure(&output, "same canonical CSS input/output");
    assert!(combined_output(&output).contains("same path"));
}

#[test]
fn css_command_missing_relative_import_exits_nonzero() {
    let temp = copied_fixture("css-failures");
    let output = run_css(
        temp.path(),
        "missing-relative-import.css",
        "compiled.css",
        Some("."),
        &["source.html"],
        &["--no-auto-source"],
    );
    assert_failure(&output, "missing relative CSS import");
    let diagnostics = combined_output(&output);
    assert!(
        diagnostics.contains("missing-relative.css"),
        "{diagnostics}"
    );
    assert!(
        diagnostics.contains("bundle") || diagnostics.contains("resolve"),
        "{diagnostics}"
    );
    assert!(!temp.path().join("compiled.css").exists());
}

#[test]
fn css_command_resolves_unscoped_package_css_exports_subpath() {
    let temp = package_export_fixture(
        "widget-css",
        r#"{"name":"widget-css","exports":{"./styles.css":"./dist/widget.css"}}"#,
        "widget-css/styles.css",
    );
    let output = run_css(
        temp.path(),
        "entry.css",
        "out.css",
        Some("."),
        &[],
        &["--no-auto-source"],
    );
    assert_success(&output, "unscoped package CSS exports subpath");
    let css = fs::read_to_string(temp.path().join("out.css")).expect("read output CSS");
    assert!(
        css.contains(".widget"),
        "package CSS was not bundled:\n{css}"
    );
}

#[test]
fn css_command_resolves_scoped_package_css_exports_subpath() {
    let temp = package_export_fixture(
        "@scope/widget",
        r#"{"name":"@scope/widget","exports":{"./styles.css":"./dist/widget.css"}}"#,
        "@scope/widget/styles.css",
    );
    let output = run_css(
        temp.path(),
        "entry.css",
        "out.css",
        Some("."),
        &[],
        &["--no-auto-source"],
    );
    assert_success(&output, "scoped package CSS exports subpath");
    let css = fs::read_to_string(temp.path().join("out.css")).expect("read output CSS");
    assert!(
        css.contains(".widget"),
        "package CSS was not bundled:\n{css}"
    );
}

#[test]
fn css_command_rejects_null_package_css_exports_subpath() {
    let temp = package_export_fixture(
        "widget-css",
        r#"{"name":"widget-css","exports":{"./styles.css":null}}"#,
        "widget-css/styles.css",
    );
    let output = run_css(
        temp.path(),
        "entry.css",
        "out.css",
        Some("."),
        &[],
        &["--no-auto-source"],
    );
    assert_failure(&output, "null package CSS exports subpath");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("null (blocked by the package)"),
        "expected null-export reason in stderr:\n{stderr}"
    );
    assert!(!temp.path().join("out.css").exists());
}

#[test]
fn css_command_real_unresolved_apply_exits_nonzero() {
    let temp = copied_fixture("css-failures");
    let output = run_css(
        temp.path(),
        "unresolved-apply.css",
        "compiled.css",
        Some("."),
        &["source.html"],
        &["--no-auto-source"],
    );
    assert_failure(&output, "leftover directive");
    let diagnostics = combined_output(&output);
    assert!(diagnostics.contains("ZW009"), "{diagnostics}");
    assert!(diagnostics.contains("@apply"), "{diagnostics}");
    assert!(!temp.path().join("compiled.css").exists());
}

#[test]
fn css_command_atomic_success_replaces_and_failure_preserves_output() {
    let success = copied_fixture("css-atomic");
    fs::write(success.path().join("compiled.css"), b"SUCCESS_SENTINEL").unwrap();
    let success_output = run_css(
        success.path(),
        "entry.css",
        "compiled.css",
        Some("."),
        &["source.html"],
        &["--no-auto-source"],
    );
    assert_success(&success_output, "atomic CSS success");
    let success_bytes = fs::read(success.path().join("compiled.css")).unwrap();
    assert_ne!(success_bytes, b"SUCCESS_SENTINEL");
    let success_css = String::from_utf8_lossy(&success_bytes);
    assert!(success_css.contains(".bg-\\[\\#334455\\]"), "{success_css}");
    assert!(!success_css.contains("SUCCESS_SENTINEL"));

    let failure = copied_fixture("css-atomic");
    fs::write(
        failure.path().join("entry.css"),
        ".broken { @apply unknown; }\n",
    )
    .unwrap();
    fs::write(failure.path().join("compiled.css"), b"FAILURE_SENTINEL").unwrap();
    let failure_output = run_css(
        failure.path(),
        "entry.css",
        "compiled.css",
        Some("."),
        &["source.html"],
        &["--no-auto-source"],
    );
    assert_failure(&failure_output, "atomic CSS failure");
    assert_eq!(
        fs::read(failure.path().join("compiled.css")).unwrap(),
        b"FAILURE_SENTINEL",
        "failed compilation must preserve the previous output bytes"
    );
}

#[test]
fn css_command_matches_build_stylesheet_for_equivalent_explicit_source_plan() {
    let outer = tempfile::tempdir().expect("create parity parent tempdir");
    let build_project = outer.path().join("build-project");
    let css_project = outer.path().join("css-project");
    copy_dir_recursive(&fixture_dir("css-build-parity"), &build_project)
        .expect("copy build-parity fixture for zfb build");
    copy_dir_recursive(&fixture_dir("css-build-parity"), &css_project)
        .expect("copy build-parity fixture for zfb css");

    let build = Command::new(zfb_binary!())
        .arg("build")
        .current_dir(&build_project)
        .output()
        .expect("spawn `zfb build` for CSS parity");
    assert_success(&build, "build-parity zfb build");
    let build_css_path = find_build_css(&build_project);
    let build_css = fs::read(&build_css_path).expect("read hashed build stylesheet");
    let build_css_text = String::from_utf8_lossy(&build_css);
    for declaration in [
        "border-top-width: 8px;",
        "border-top-style: solid;",
        "min-width: 30%;",
        "margin-top: -1px;",
    ] {
        assert!(
            build_css_text.contains(declaration),
            "production build omitted multiline JSX declaration {declaration}:\n{build_css_text}"
        );
    }

    // `zfb build` scans its conventional roots; the explicit standalone root
    // scans the same source tree. Both plans exclude build output, and the
    // fixture contains no CSS Modules, package roots or generated sources.
    let standalone = run_css(
        &css_project,
        "styles/global.css",
        "../standalone.css",
        Some("."),
        &["."],
        &["--no-auto-source"],
    );
    assert_success(&standalone, "build-parity standalone zfb css");
    let standalone_css =
        fs::read(outer.path().join("standalone.css")).expect("read standalone CSS parity output");
    assert_eq!(
        build_css,
        standalone_css,
        "build stylesheet {} and equivalent standalone wind output must be byte-identical",
        build_css_path.display()
    );
}

#[test]
fn declared_project_root_matches_build_css_and_both_audit_plans() {
    let temp = copied_fixture("css-build-parity");
    let project = temp.path();
    fs::write(
        project.join("zfb.config.json"),
        r#"{"wind":{"sources":{"roots":["./widgets"]}}}"#,
    )
    .unwrap();
    fs::create_dir(project.join("widgets")).unwrap();
    fs::write(
        project.join("widgets/card.tsx"),
        "export const card = <div class=\"bg-[#f10a55] custom-root-audit-probe\" />;\n",
    )
    .unwrap();
    fs::write(
        project.join("widgets/types.d.ts"),
        "export declare const ghost: 'bg-[#d0d0d0]';\n",
    )
    .unwrap();

    let build = Command::new(zfb_binary!())
        .arg("build")
        .current_dir(project)
        .output()
        .expect("spawn build with declared root");
    assert_success(&build, "declared-root build");
    let build_css = fs::read_to_string(find_build_css(project)).unwrap();

    let css = run_css(
        project,
        "styles/global.css",
        "standalone.css",
        Some("."),
        &[],
        &[],
    );
    assert_success(&css, "declared-root standalone css");
    let standalone_css = fs::read_to_string(project.join("standalone.css")).unwrap();
    for (mode, output) in [("build", &build_css), ("css", &standalone_css)] {
        assert!(output.contains("f10a55"), "{mode} omitted widgets/card.tsx");
        assert!(
            !output.contains("d0d0d0"),
            "{mode} included widgets/types.d.ts"
        );
    }

    for mode in ["build", "standalone"] {
        let audit = run_wind_audit(project, &["--plan", mode]);
        assert_success(&audit, &format!("declared-root {mode} audit"));
        let report = process_stdout(&audit);
        assert!(
            report.contains("root root/widgets widgets (required)"),
            "{report}"
        );
        assert!(
            report.contains("excluded **/*.d.ts (declaration files)"),
            "{report}"
        );
        assert!(report.contains("custom-root-audit-probe"), "{report}");
        assert!(!report.contains("d0d0d0"), "{report}");
    }
}

#[cfg(unix)]
#[test]
fn declared_project_root_symlink_keeps_relative_labels_and_paths() {
    let temp = tempfile::tempdir().expect("create symlinked CSS command fixture");
    let copied = copied_fixture("css-build-parity");
    let project = temp.path().join("project");
    copy_dir_recursive(copied.path(), &project).expect("copy CSS command fixture into project");
    let project_link = temp.path().join("project-link");
    std::os::unix::fs::symlink(&project, &project_link).expect("symlink project root");

    fs::write(
        project.join("zfb.config.json"),
        r#"{"wind":{"sources":{"roots":["./widgets"]}}}"#,
    )
    .unwrap();
    fs::create_dir(project.join("widgets")).unwrap();
    fs::write(
        project.join("widgets/card.tsx"),
        "export const card = <div class=\"bg-missing\" />;\n",
    )
    .unwrap();

    for mode in ["build", "standalone"] {
        let audit = run_wind_audit(&project_link, &["--plan", mode]);
        assert_success(&audit, &format!("symlinked declared-root {mode} audit"));
        let report = process_stdout(&audit);
        let declared_root_line = report
            .lines()
            .find(|line| line.trim_start().starts_with("root root/"))
            .unwrap_or_else(|| panic!("declared-root line missing from {mode} report:\n{report}"));
        assert_eq!(
            declared_root_line.trim(),
            "root root/widgets widgets (required)",
            "declared-root line must stay relative:\n{report}"
        );
        assert!(!declared_root_line.contains("/../"), "{declared_root_line}");
        assert!(
            !declared_root_line.contains(project.to_string_lossy().as_ref()),
            "{declared_root_line}"
        );
        assert!(
            !declared_root_line.contains(project_link.to_string_lossy().as_ref()),
            "{declared_root_line}"
        );

        let json_audit = run_wind_audit(&project_link, &["--plan", mode, "--json"]);
        assert_success(
            &json_audit,
            &format!("symlinked declared-root {mode} JSON audit"),
        );
        let document: serde_json::Value = serde_json::from_slice(&json_audit.stdout)
            .unwrap_or_else(|error| panic!("{error}:\n{}", process_stdout(&json_audit)));
        let roots = document["coverage"]["roots"]
            .as_array()
            .expect("audit JSON coverage roots");
        let declared_root = roots
            .iter()
            .find(|root| root["label"] == "root/widgets")
            .unwrap_or_else(|| panic!("root/widgets missing from audit JSON:\n{document}"));
        assert_eq!(declared_root["path"], "widgets");

        let source_id = document["report"]["diagnostics"]
            .as_array()
            .expect("audit JSON diagnostics")
            .iter()
            .find_map(|diagnostic| diagnostic["origin"]["sourceId"].as_str())
            .filter(|source_id| source_id.starts_with("root/widgets:"))
            .unwrap_or_else(|| {
                panic!("root/widgets source id missing from audit JSON:\n{document}")
            });
        assert_eq!(source_id, "root/widgets:card.tsx");
        assert!(!source_id.contains(project.to_string_lossy().as_ref()));
        assert!(!source_id.contains(project_link.to_string_lossy().as_ref()));
    }

    fs::write(
        project.join("widgets/card.tsx"),
        "export const card = <div />;\n",
    )
    .unwrap();
    let manifest = Command::new(zfb_binary!())
        .args([
            "wind",
            "manifest",
            "--producer",
            "symlink-test",
            "--output",
            "wind.json",
            "--project-root",
        ])
        .arg(&project_link)
        .arg("--no-auto-source")
        .current_dir(&project_link)
        .output()
        .expect("spawn `zfb wind manifest` on symlinked project");
    assert_success(&manifest, "symlinked declared-root manifest");
    let manifest_report = process_stdout(&manifest);
    assert!(
        manifest_report.contains("root root/widgets widgets (required)"),
        "{manifest_report}"
    );
}

fn root_package_isolation_fixture(root: &Path) -> PathBuf {
    let app = root.join("app");
    fs::create_dir_all(app.join("pages")).unwrap();
    fs::create_dir_all(app.join("styles")).unwrap();
    fs::create_dir_all(app.join("required")).unwrap();
    fs::write(
        root.join("pnpm-workspace.yaml"),
        "packages:\n  - '.'\n  - 'app'\n",
    )
    .unwrap();
    fs::write(
        root.join("package.json"),
        r#"{"name":"wind-root-workspace","private":true}"#,
    )
    .unwrap();
    fs::write(
        root.join("root.tsx"),
        "export const RootOnly = () => <div class=\"text-root-only\" />;\n",
    )
    .unwrap();
    fs::write(
        app.join("package.json"),
        r#"{"name":"wind-app","private":true}"#,
    )
    .unwrap();
    fs::write(app.join("styles/global.css"), "/* app styles */\n").unwrap();
    fs::write(
        app.join("pages/index.tsx"),
        "import \"../styles/global.css\";\nexport default () => <main class=\"p-4\" />;\n",
    )
    .unwrap();
    fs::write(
        app.join("required/declared.tsx"),
        "export const Declared = () => <section class=\"m-2\" />;\n",
    )
    .unwrap();
    app
}

fn write_root_package_isolation_json(app: &Path, root_package: Option<bool>) {
    let mut sources = serde_json::json!({"roots": ["required"]});
    if let Some(enabled) = root_package {
        sources["rootPackage"] = serde_json::json!(enabled);
    }
    let config = serde_json::json!({
        "wind": {
            "tokens": {"spacingUnit": "0.25rem"},
            "sources": sources
        }
    });
    fs::write(
        app.join("zfb.config.json"),
        serde_json::to_vec_pretty(&config).unwrap(),
    )
    .unwrap();
}

#[test]
fn root_package_wind_source_isolation_is_scoped_and_keeps_other_inputs() {
    let temp = tempfile::tempdir().expect("create root-package isolation workspace");
    let workspace = temp.path().canonicalize().unwrap();
    let app = root_package_isolation_fixture(&workspace);
    let build = |project: &Path| {
        Command::new(zfb_binary!())
            .arg("build")
            .current_dir(project)
            .output()
            .expect("spawn root-package isolation `zfb build`")
    };
    let audit = |project: &Path, plan: &str, fail_on_error: bool| {
        let mut command = Command::new(zfb_binary!());
        command
            .args(["wind", "audit", "--plan", plan, "--project-root"])
            .arg(project)
            .current_dir(project);
        if fail_on_error {
            command.args(["--fail-on", "error"]);
        }
        command
            .output()
            .expect("spawn root-package isolation `zfb wind audit`")
    };

    // Omission keeps the existing behavior: an explicitly claimed workspace
    // root is an implicit Wind source and its unresolved text utility is ZW006.
    write_root_package_isolation_json(&app, None);
    let default_build = build(&app);
    assert_failure(&default_build, "rootPackage omitted in a claimed workspace");
    let default_output = combined_output(&default_build);
    assert!(default_output.contains("ZW006"), "{default_output}");
    assert!(
        default_output.contains("text-root-only"),
        "{default_output}"
    );

    // The explicit true setting retains the root source in the build plan.
    write_root_package_isolation_json(&app, Some(true));
    let enabled_audit = audit(&app, "build", true);
    assert_failure(&enabled_audit, "rootPackage true build-plan audit");
    let enabled_stdout = process_stdout(&enabled_audit);
    let root_package_entry = format!(
        "root root-package {} (required)",
        zfb_types::ordinary_posix_path_string(&workspace)
    );
    assert!(
        enabled_stdout.contains(&root_package_entry),
        "{enabled_stdout}"
    );
    assert!(
        enabled_stdout.contains("text-root-only"),
        "{enabled_stdout}"
    );
    assert!(enabled_stdout.contains("ZW006"), "{enabled_stdout}");

    // false removes only the implicit root scan. The app's conventional page
    // and its explicit required root still compile, and build audit reports
    // the same project-owned sources without a root-package entry.
    write_root_package_isolation_json(&app, Some(false));
    let isolated_build = build(&app);
    assert_success(&isolated_build, "rootPackage false build");
    let css = fs::read_to_string(find_build_css(&app)).unwrap();
    assert!(css.contains(".p-4"), "app page utility missing:\n{css}");
    assert!(
        css.contains(".m-2"),
        "declared required-root utility missing:\n{css}"
    );
    assert!(
        !css.contains("text-root-only"),
        "root utility leaked:\n{css}"
    );

    let isolated_audit = audit(&app, "build", false);
    assert_success(&isolated_audit, "rootPackage false build-plan audit");
    let isolated_stdout = process_stdout(&isolated_audit);
    assert!(
        isolated_stdout.contains("wind audit plan: build\n"),
        "{isolated_stdout}"
    );
    assert!(
        isolated_stdout.contains("root root/app/required required (required)"),
        "declared project root missing from build audit:\n{isolated_stdout}"
    );
    assert!(
        !isolated_stdout.contains("root-package"),
        "{isolated_stdout}"
    );
    assert!(
        !isolated_stdout.contains("text-root-only"),
        "{isolated_stdout}"
    );

    // The standalone audit remains scoped to app even when the implicit
    // build/dev root scan is enabled.
    write_root_package_isolation_json(&app, Some(true));
    let standalone_audit = audit(&app, "standalone", false);
    assert_success(&standalone_audit, "standalone audit with rootPackage true");
    let standalone_stdout = process_stdout(&standalone_audit);
    assert!(
        standalone_stdout.contains("wind audit plan: standalone\n"),
        "{standalone_stdout}"
    );
    assert!(
        !standalone_stdout.contains("root-package"),
        "{standalone_stdout}"
    );
    assert!(
        !standalone_stdout.contains("text-root-only"),
        "{standalone_stdout}"
    );

    // A project's own missing token remains an error with rootPackage false.
    write_root_package_isolation_json(&app, Some(false));
    fs::write(
        app.join("pages/index.tsx"),
        "import \"../styles/global.css\";\nexport default () => <main class=\"text-app-missing\" />;\n",
    )
    .unwrap();
    let missing_token_build = build(&app);
    assert_failure(
        &missing_token_build,
        "app-local missing token with rootPackage false",
    );
    let missing_output = combined_output(&missing_token_build);
    assert!(missing_output.contains("ZW006"), "{missing_output}");
    assert!(
        missing_output.contains("text-app-missing"),
        "{missing_output}"
    );
    assert!(
        !missing_output.contains("text-root-only"),
        "{missing_output}"
    );

    // Removing the `.` workspace claim keeps the root out even when enabled.
    fs::write(
        app.join("pages/index.tsx"),
        "import \"../styles/global.css\";\nexport default () => <main class=\"p-4\" />;\n",
    )
    .unwrap();
    fs::write(
        workspace.join("pnpm-workspace.yaml"),
        "packages:\n  - 'app'\n",
    )
    .unwrap();
    write_root_package_isolation_json(&app, Some(true));
    let unclaimed_audit = audit(&app, "build", true);
    assert_success(
        &unclaimed_audit,
        "build-plan audit without a root package claim",
    );
    let unclaimed_stdout = process_stdout(&unclaimed_audit);
    assert!(
        !unclaimed_stdout.contains("root-package"),
        "{unclaimed_stdout}"
    );
    assert!(
        !unclaimed_stdout.contains("text-root-only"),
        "{unclaimed_stdout}"
    );

    // Exercise the real TS evaluator and definePreset stamping/merge path.
    // The preset opts out while the project adds an owner-relative required
    // root; omission at the project level must inherit the preset's false.
    fs::write(
        workspace.join("pnpm-workspace.yaml"),
        "packages:\n  - '.'\n  - 'app'\n",
    )
    .unwrap();
    fs::remove_file(app.join("zfb.config.json")).unwrap();
    fs::write(
        app.join("zfb.config.ts"),
        r#"import { defineConfig, definePreset } from "zfb/config";

const isolation = definePreset("@fixture/root-policy", {
  wind: { sources: { rootPackage: false } }
});

export default defineConfig({
  presets: [isolation],
  wind: { tokens: { spacingUnit: "0.25rem" }, sources: { roots: ["required"] } }
});
"#,
    )
    .unwrap();
    fs::write(
        app.join("pages/index.tsx"),
        "import \"../styles/global.css\";\nexport default () => <main class=\"p-4\" />;\n",
    )
    .unwrap();
    let preset_audit = audit(&app, "build", true);
    assert_success(&preset_audit, "TypeScript definePreset rootPackage opt-out");
    let preset_stdout = process_stdout(&preset_audit);
    assert!(
        preset_stdout.contains("wind audit plan: build\n"),
        "{preset_stdout}"
    );
    assert!(
        preset_stdout.contains("root root/app/required required (required)"),
        "project source declaration missing after definePreset merge:\n{preset_stdout}"
    );
    assert!(!preset_stdout.contains("root-package"), "{preset_stdout}");
    assert!(!preset_stdout.contains("text-root-only"), "{preset_stdout}");
}

#[test]
fn wind_audit_prints_its_plan_and_build_plan_honors_source_exclusions() {
    let temp = wind_audit_fixture(
        r#"{"wind":{"sources":{"exclude":["src/**/__tests__/**"]}}}"#,
        "export default () => <div class=\"block\" />;\n",
    );
    let fixture = temp.path().join("src/__tests__/a.test.tsx");
    fs::create_dir_all(fixture.parent().expect("fixture parent")).expect("create fixture dir");
    fs::write(
        &fixture,
        "export default () => <div class=\"bg-missing\" />;\n",
    )
    .expect("write excluded fixture");

    for (flags, mode) in [
        (&[][..], "standalone"),
        (&["--plan", "standalone"][..], "standalone"),
        (&["--plan", "build"][..], "build"),
    ] {
        let output = run_wind_audit(temp.path(), flags);
        let stdout = process_stdout(&output);
        let stderr = process_stderr(&output);
        assert!(
            output.status.success(),
            "{mode} audit should succeed\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        assert!(
            stdout.contains(&format!("wind audit plan: {mode}\n")),
            "{stdout}"
        );
        assert!(stdout.contains("  root default/src src "), "{stdout}");
        assert!(
            stdout.contains("  excluded src/**/__tests__/** (wind.sources.exclude from project)"),
            "{stdout}"
        );
        assert!(
            !stdout.contains("bg-missing"),
            "an excluded source reached the {mode} audit:\n{stdout}"
        );
    }
}

#[test]
fn wind_audit_clean_project_succeeds_with_complete_report() {
    let temp = wind_audit_fixture(
        r#"{"wind":{"spec":1}}"#,
        "export default () => <div class=\"block\" />;\n",
    );
    let output = run_wind_audit(temp.path(), &[]);
    let stdout = process_stdout(&output);
    let stderr = process_stderr(&output);

    assert!(
        output.status.success(),
        "clean audit should succeed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("outcome: complete"),
        "unexpected stdout:\n{stdout}"
    );
    assert!(
        stderr.is_empty(),
        "clean audit should not write to stderr:\n{stderr}"
    );
}

#[test]
fn wind_audit_reports_default_theme_vars_only_for_enabled_audit() {
    let css = "@import './tokens.css';\n.a { font-weight: var(--font-weight-normal); font-size: var(--text-2xl); }\n.b { gap: var(--spacing); font-weight: var(--font-weight-normal); }\n.c { font-weight: var(--font-weight-normal, 400); }\n";
    let temp = wind_audit_fixture(
        r#"{"wind":{"spec":1,"tokens":{"fontWeights":{"normal":"400"}}}}"#,
        "export default () => <div class=\"block\" />;\n",
    );
    let styles = temp.path().join("src/styles");
    fs::create_dir_all(&styles).unwrap();
    fs::write(styles.join("global.css"), css).unwrap();
    fs::write(styles.join("tokens.css"), ":root { --other: 1; }\n").unwrap();

    let audit = run_wind_audit(temp.path(), &["--json", "--fail-on", "warning"]);
    assert_success(&audit, "auditInfo does not fail warning threshold");
    let document: serde_json::Value = serde_json::from_slice(&audit.stdout).unwrap();
    assert_eq!(document["report"]["outcome"], "complete");
    let rows: Vec<_> = document["report"]["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["code"] == "ZW016")
        .collect();
    assert_eq!(rows.len(), 4, "{document}");
    for row in &rows {
        assert_eq!(row["severity"], "auditInfo");
        assert_eq!(row["origin"]["path"], "src/styles/global.css");
        assert!(row["origin"]["line"].as_u64().unwrap() > 0);
        assert!(row["origin"]["byteColumn"].as_u64().unwrap() > 0);
        assert!(row["origin"]["byteOffset"].as_u64().is_some());
    }
    assert_eq!(
        rows.iter()
            .filter(|row| row["candidate"] == "--font-weight-normal")
            .count(),
        2
    );

    let text = run_wind_audit(temp.path(), &[]);
    assert_success(&text, "text audit");
    let rendered = process_stdout(&text);
    assert!(
        rendered.contains("ZW016 auditInfo at src/styles/global.css:2:"),
        "{rendered}"
    );
    let grouped = run_wind_audit(temp.path(), &["--group"]);
    assert_success(&grouped, "grouped audit");
    assert!(process_stdout(&grouped).contains("[ZW016 auditInfo]"));
    let filtered = run_wind_audit(temp.path(), &["--severity", "warning"]);
    assert_success(&filtered, "warning filter");
    assert!(!process_stdout(&filtered).contains("ZW016"));

    fs::write(
        temp.path().join("zfb.config.json"),
        r#"{"wind":{"spec":1,"strict":true,"tokens":{"fontWeights":{"normal":"400"}}}}"#,
    )
    .unwrap();
    let strict = run_wind_audit(temp.path(), &["--json", "--fail-on", "warning"]);
    assert_failure(&strict, "strict ZW016 warning threshold");
    let strict_json: serde_json::Value = serde_json::from_slice(&strict.stdout).unwrap();
    assert_eq!(
        strict_json["report"]["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["code"] == "ZW016" && row["severity"] == "warning")
            .count(),
        4
    );

    fs::write(
        styles.join("tokens.css"),
        ":root { --font-weight-normal: 400; }\n",
    )
    .unwrap();
    let declared = run_wind_audit(temp.path(), &["--json"]);
    assert_success(&declared, "imported declaration audit");
    let declared_json: serde_json::Value = serde_json::from_slice(&declared.stdout).unwrap();
    assert!(!declared_json["report"]["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["code"] == "ZW016" && row["candidate"] == "--font-weight-normal"));

    fs::write(temp.path().join("zfb.config.json"), r#"{"wind":false}"#).unwrap();
    let disabled = run_wind_audit(temp.path(), &["--json"]);
    assert_success(&disabled, "disabled wind audit");
    let disabled_json: serde_json::Value = serde_json::from_slice(&disabled.stdout).unwrap();
    assert_eq!(disabled_json["report"]["outcome"], "generation_disabled");
    assert!(!disabled_json["report"]["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["code"] == "ZW016"));
}

#[test]
fn wind_cli_reports_authored_class_hint_and_reservation_controls_css() {
    let temp = wind_audit_fixture(
        r#"{"wind":{"spec":1}}"#,
        "const unrelated = 'text-link';\nexport default ({ active }) => <div class=\"text-link border-t-soft flex-row-custom ordinary-class\" className={`hover:text-link ${active ? 'block' : ''}`} />;\n",
    );
    let default = run_wind_audit(temp.path(), &[]);
    let stdout = process_stdout(&default);
    assert!(
        default.status.success(),
        "{stdout}\n{}",
        process_stderr(&default)
    );
    for candidate in ["text-link", "border-t-soft", "flex-row-custom"] {
        assert!(
            stdout.contains(&format!(
                "wind.authoredClasses: {{ \"{candidate}\": true }}"
            )),
            "{stdout}"
        );
    }
    assert!(
        stdout.contains("wind.authoredClasses: { \"hover:text-link\": true }"),
        "{stdout}"
    );
    assert!(stdout.contains("ZW006 auditInfo"), "{stdout}");
    assert!(
        stdout.contains("No generated utility CSS is emitted"),
        "{stdout}"
    );
    assert!(
        !stdout.contains("wind.authoredClasses: { \"ordinary-class\""),
        "{stdout}"
    );

    let strict = run_wind_audit(temp.path(), &["--fail-on", "error"]);
    assert!(!strict.status.success());
    assert!(process_stderr(&strict).contains("--fail-on error"));

    let explain = Command::new(zfb_binary!())
        .args(["wind", "explain", "text-link", "--project-root"])
        .arg(temp.path())
        .current_dir(temp.path())
        .output()
        .expect("spawn `zfb wind explain`");
    assert!(explain.status.success(), "{}", process_stderr(&explain));
    assert!(process_stdout(&explain).contains("wind.authoredClasses: { \"text-link\": true }"));

    fs::write(
        temp.path().join("entry.css"),
        ".text-link { color: red; }\n",
    )
    .unwrap();
    let unreserved = run_css(
        temp.path(),
        "entry.css",
        "out.css",
        Some("."),
        &["src/a.tsx"],
        &["--no-auto-source"],
    );
    assert!(
        !unreserved.status.success(),
        "{}",
        process_stdout(&unreserved)
    );
    assert!(process_stderr(&unreserved).contains("wind.authoredClasses: { \"text-link\": true }"));
    assert!(!temp.path().join("out.css").exists());

    fs::write(
        temp.path().join("zfb.config.json"),
        r#"{"wind":{"spec":1,"authoredClasses":{"text-link":true,"border-t-soft":true,"flex-row-custom":true,"hover:text-link":true}}}"#,
    ).unwrap();
    let reserved = run_css(
        temp.path(),
        "entry.css",
        "out.css",
        Some("."),
        &["src/a.tsx"],
        &["--no-auto-source"],
    );
    assert!(reserved.status.success(), "{}", process_stderr(&reserved));
    let css = fs::read_to_string(temp.path().join("out.css")).unwrap();
    assert!(
        css.contains(".text-link"),
        "authored CSS should remain: {css}"
    );
    assert!(
        !css.contains(".border-t-soft") && !css.contains(".flex-row-custom"),
        "reserved utilities should not emit: {css}"
    );
}

#[test]
fn wind_audit_invalid_configuration_prints_report_and_fails() {
    let temp = wind_audit_fixture(
        r#"{"wind":{"spec":1,"tokens":{"radii":{"full":"9999px"}}}}"#,
        "export default () => <div class=\"block\" />;\n",
    );
    let output = run_wind_audit(temp.path(), &[]);
    let stdout = process_stdout(&output);
    let stderr = process_stderr(&output);

    assert!(
        !output.status.success(),
        "invalid configuration should fail\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("outcome: invalid configuration"),
        "unexpected stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("ZW007"),
        "invalid configuration report must contain ZW007:\n{stdout}"
    );
    assert!(
        stderr.contains("wind audit: invalid configuration"),
        "stderr should summarize the failure:\n{stderr}"
    );
}

#[test]
fn wind_audit_error_threshold_is_opt_in_and_includes_complete_report() {
    let temp = wind_audit_fixture(
        r#"{"wind":{"spec":1}}"#,
        "export default () => <div class=\"rounded-lg md:block\" />;\n",
    );

    let default_output = run_wind_audit(temp.path(), &[]);
    let default_stdout = process_stdout(&default_output);
    let default_stderr = process_stderr(&default_output);
    assert!(
        default_output.status.success(),
        "default audit should succeed\nstdout:\n{default_stdout}\nstderr:\n{default_stderr}"
    );
    assert!(
        default_stdout.contains("outcome: complete"),
        "unexpected stdout:\n{default_stdout}"
    );
    assert!(
        default_stdout.contains("ZW006"),
        "missing-token finding must be reported:\n{default_stdout}"
    );
    assert!(
        default_stdout.contains("ZW002"),
        "unknown-variant finding must be reported:\n{default_stdout}"
    );
    assert!(
        default_stderr.contains("--fail-on error"),
        "stderr should explain the strict threshold:\n{default_stderr}"
    );

    let strict_output = run_wind_audit(temp.path(), &["--fail-on", "error"]);
    let strict_stdout = process_stdout(&strict_output);
    let strict_stderr = process_stderr(&strict_output);
    assert!(
        !strict_output.status.success(),
        "strict audit should fail\nstdout:\n{strict_stdout}\nstderr:\n{strict_stderr}"
    );
    assert!(
        strict_stdout.contains("outcome: complete"),
        "strict failure should preserve the report:\n{strict_stdout}"
    );
    assert!(
        strict_stdout.contains("ZW006"),
        "strict report is missing ZW006:\n{strict_stdout}"
    );
    assert!(
        strict_stdout.contains("ZW002"),
        "strict report is missing ZW002:\n{strict_stdout}"
    );
    assert!(
        strict_stderr.contains("wind audit:"),
        "stderr should summarize the strict failure:\n{strict_stderr}"
    );
    assert!(
        strict_stderr.contains("--fail-on error"),
        "stderr should name the threshold:\n{strict_stderr}"
    );
}

#[test]
fn wind_audit_translate_axes_compose_but_same_axis_conflicts_remain() {
    let temp = wind_audit_fixture(
        r#"{"wind":{"spec":1}}"#,
        "export default () => <div class=\"translate-x-1/2 translate-y-1/2\" />;\n",
    );
    for flags in [vec![], vec!["--group"]] {
        let output = run_wind_audit(temp.path(), &flags);
        assert!(output.status.success(), "{}", combined_output(&output));
        assert!(!process_stdout(&output).contains("ZW013"));
    }
    let json = run_wind_audit(temp.path(), &["--json"]);
    assert!(json.status.success(), "{}", combined_output(&json));
    let document: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(document["report"]["conflicts"], serde_json::json!([]));
    assert_eq!(document["report"]["diagnostics"], serde_json::json!([]));
    assert_eq!(
        run_wind_audit(temp.path(), &["--group", "--json"]).stdout,
        json.stdout
    );

    fs::write(
        temp.path().join("src/a.tsx"),
        "export default () => <div class=\"translate-x-px translate-x-full\" />;\n",
    )
    .unwrap();
    for flags in [vec![], vec!["--group"]] {
        let output = run_wind_audit(temp.path(), &flags);
        assert!(output.status.success(), "{}", combined_output(&output));
        assert!(process_stdout(&output).contains("ZW013 auditInfo"));
    }
    let json = run_wind_audit(temp.path(), &["--json"]);
    assert!(json.status.success(), "{}", combined_output(&json));
    let document: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(document["report"]["conflicts"].as_array().unwrap().len(), 1);
    assert_eq!(
        document["report"]["conflicts"][0]["overlappingProperties"],
        serde_json::json!(["--zw-translate-x", "translate"])
    );
}

#[test]
fn wind_audit_group_summarizes_text_without_changing_json_or_exit_policy() {
    let temp = wind_audit_fixture(
        r#"{"wind":{"spec":1}}"#,
        concat!(
            "const saved = 'rounded-lg';\n",
            "export default () => <div class=\"panel-card panel-card rounded-lg rounded-lg hover:rounded-lg\" />;\n",
        ),
    );
    fs::write(
        temp.path().join("src/b.tsx"),
        "export default () => <div class=\"panel-card rounded-lg\" />;\n",
    )
    .expect("write second audit source");

    let grouped = run_wind_audit(temp.path(), &["--group"]);
    let grouped_stdout = process_stdout(&grouped);
    assert!(
        grouped.status.success(),
        "default exit policy should remain successful\nstdout:\n{grouped_stdout}\nstderr:\n{}",
        process_stderr(&grouped)
    );
    assert!(
        grouped_stdout.contains("panel-card x3, first at default/src:a.tsx:2:"),
        "{grouped_stdout}"
    );
    assert!(
        grouped_stdout.contains("rounded-lg [ZW006 error] x3, first at default/src:a.tsx:2:"),
        "{grouped_stdout}"
    );
    assert!(
        grouped_stdout.contains("hover:rounded-lg [ZW006 error] x1, first at default/src:a.tsx:2:"),
        "{grouped_stdout}"
    );
    assert!(
        grouped_stdout.contains("rounded-lg [ZW006 auditInfo] x1, first at default/src:a.tsx:1:"),
        "{grouped_stdout}"
    );
    assert_eq!(grouped_stdout.matches("panel-card x3,").count(), 1);

    let default = run_wind_audit(temp.path(), &[]);
    let default_stdout = process_stdout(&default);
    assert!(default_stdout.contains("panel-card at default/src:a.tsx:2:"));
    assert!(default_stdout.contains("panel-card at default/src:b.tsx:1:"));
    assert_eq!(
        default_stdout.matches("panel-card at default/src:").count(),
        3
    );
    assert!(!default_stdout.contains("panel-card x3,"));

    let strict = run_wind_audit(temp.path(), &["--group", "--fail-on", "error"]);
    assert!(
        !strict.status.success(),
        "grouping must not hide error findings\nstdout:\n{}\nstderr:\n{}",
        process_stdout(&strict),
        process_stderr(&strict)
    );
    assert!(process_stderr(&strict).contains("--fail-on error"));

    let strict_filtered = run_wind_audit(
        temp.path(),
        &["--group", "--fail-on", "error", "--severity", "warning"],
    );
    assert!(
        !strict_filtered.status.success(),
        "severity filtering must not change the grouped exit verdict\nstdout:\n{}\nstderr:\n{}",
        process_stdout(&strict_filtered),
        process_stderr(&strict_filtered)
    );
    assert!(process_stderr(&strict_filtered).contains("--fail-on error"));
    let filtered_stdout = process_stdout(&strict_filtered);
    // --severity is a minimum: warning keeps errors and hides auditInfo.
    assert!(
        filtered_stdout.contains("rounded-lg [ZW006 error] x3,"),
        "{filtered_stdout}"
    );
    assert!(
        !filtered_stdout.contains("rounded-lg [ZW006 auditInfo]"),
        "{filtered_stdout}"
    );

    let json = run_wind_audit(temp.path(), &["--json"]);
    let grouped_json = run_wind_audit(temp.path(), &["--group", "--json"]);
    assert_eq!(grouped_json.stdout, json.stdout);
}

#[test]
fn owned_factory_class_prop_fails_audit_and_build() {
    let source = "import { h as make } from '@takazudo/zfb/zudo-react';\nexport default function Page() { return make('main', { class: 'rounded-missing-token' }); }\n";
    let temp = wind_audit_fixture(r#"{"wind":{"spec":1}}"#, source);
    fs::create_dir_all(temp.path().join("pages")).unwrap();
    fs::write(temp.path().join("pages/index.ts"), source).unwrap();

    let audit = run_wind_audit(temp.path(), &["--fail-on", "error"]);
    let stdout = process_stdout(&audit);
    assert!(
        !audit.status.success(),
        "audit accepted owned factory class:\n{stdout}"
    );
    assert!(
        stdout.contains("ZW006 error") && stdout.contains("rounded-missing-token"),
        "{stdout}"
    );

    let build = Command::new(zfb_binary!())
        .arg("build")
        .current_dir(temp.path())
        .output()
        .expect("spawn build for owned factory class");
    let output = format!("{}{}", process_stdout(&build), process_stderr(&build));
    assert!(
        !build.status.success(),
        "build accepted owned factory class:\n{output}"
    );
    assert!(
        output.contains("ZW006") && output.contains("rounded-missing-token"),
        "{output}"
    );
}

#[test]
fn wind_audit_info_does_not_fail_warning_threshold() {
    let temp = wind_audit_fixture(
        r#"{"wind":{"spec":1}}"#,
        "export default () => <div class=\"block flex\" />;\n",
    );
    let output = run_wind_audit(temp.path(), &["--fail-on", "warning"]);
    let stdout = process_stdout(&output);
    let stderr = process_stderr(&output);

    assert!(
        output.status.success(),
        "auditInfo should not fail a warning threshold\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("outcome: complete"),
        "unexpected stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("ZW013 auditInfo"),
        "property conflict should be auditInfo:\n{stdout}"
    );
    assert!(
        stderr.is_empty(),
        "auditInfo should not write a threshold summary:\n{stderr}"
    );
}

#[test]
fn wind_token_override_is_explainable_and_audit_info_only() {
    let override_project = wind_audit_fixture(
        r##"{"presets":[{"wind":{"tokens":{"colors":{"bg":"#ffffff"}}}}],"wind":{"tokens":{"colors":{"bg":"#ff00ff","panel":"#eeeeee"}}}}"##,
        "export default () => <div class=\"bg-bg\" />;\n",
    );

    let explain = run_wind_explain(override_project.path(), "bg-bg", &[]);
    let explain_text = process_stdout(&explain);
    assert!(
        explain.status.success(),
        "{explain_text}\n{}",
        process_stderr(&explain)
    );
    assert!(
        explain_text.contains("token: bg (colors) -> --zw-color-bg = #ff00ff"),
        "{explain_text}"
    );
    assert!(
        explain_text.contains("origin: host override of preset[0]: \"#ffffff\" -> \"#ff00ff\""),
        "{explain_text}"
    );

    let explain_json = run_wind_explain(override_project.path(), "bg-bg", &["--json"]);
    assert!(
        explain_json.status.success(),
        "{}",
        process_stderr(&explain_json)
    );
    let explain_document: serde_json::Value =
        serde_json::from_slice(&explain_json.stdout).expect("parse explain JSON");
    assert_eq!(
        explain_document["explanations"][0]["tokenResolutions"][0]["hostOverride"],
        serde_json::json!({
            "presetIndex": 0,
            "previousValue": "#ffffff",
            "finalValue": "#ff00ff"
        })
    );
    assert!(explain_document.get("sourcePath").is_none());

    let audit = run_wind_audit(override_project.path(), &[]);
    let audit_text = process_stdout(&audit);
    assert!(
        audit.status.success(),
        "{audit_text}\n{}",
        process_stderr(&audit)
    );
    assert!(
        audit_text.contains("ZW015 auditInfo at wind.tokens.colors.bg: colors.bg:"),
        "{audit_text}"
    );
    assert!(
        audit_text.contains("host value overrides preset[0]: \"#ffffff\" -> \"#ff00ff\""),
        "{audit_text}"
    );

    let audit_json = run_wind_audit(override_project.path(), &["--json"]);
    assert!(
        audit_json.status.success(),
        "{}",
        process_stderr(&audit_json)
    );
    let audit_document: serde_json::Value =
        serde_json::from_slice(&audit_json.stdout).expect("parse audit JSON");
    let token_diagnostic = audit_document["report"]["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|diagnostic| diagnostic["code"] == "ZW015")
        .expect("host token override audit diagnostic");
    assert_eq!(token_diagnostic["severity"], "auditInfo");
    assert_eq!(token_diagnostic["candidate"], "colors.bg");
    assert_eq!(
        token_diagnostic["origin"]["keyPath"],
        "wind.tokens.colors.bg"
    );
    assert_eq!(
        token_diagnostic["message"],
        "host value overrides preset[0]: \"#ffffff\" -> \"#ff00ff\""
    );

    for threshold in ["error", "warning"] {
        let strict = run_wind_audit(override_project.path(), &["--fail-on", threshold, "--json"]);
        assert!(
            strict.status.success(),
            "auditInfo must not fail --fail-on {threshold}\nstdout:\n{}\nstderr:\n{}",
            process_stdout(&strict),
            process_stderr(&strict)
        );
    }

    let quiet_project = wind_audit_fixture(
        r##"{"presets":[{"wind":{"tokens":{"colors":{"bg":"#ffffff"}}}}],"wind":{"tokens":{"colors":{"bg":"#ffffff","panel":"#eeeeee"}}}}"##,
        "export default () => <div class=\"bg-bg\" />;\n",
    );
    let quiet_audit = run_wind_audit(quiet_project.path(), &["--json"]);
    assert!(
        quiet_audit.status.success(),
        "{}",
        process_stderr(&quiet_audit)
    );
    let quiet_document: serde_json::Value =
        serde_json::from_slice(&quiet_audit.stdout).expect("parse quiet audit JSON");
    assert!(!quiet_document["report"]["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|diagnostic| diagnostic["code"] == "ZW015"));
}

#[test]
fn wind_token_override_does_not_warn_or_fail_a_real_build() {
    let temp = copied_fixture("css-build-parity");
    fs::write(
        temp.path().join("zfb.config.json"),
        r##"{"presets":[{"wind":{"tokens":{"colors":{"brand":"#123456"}}}}],"wind":{"tokens":{"colors":{"brand":"#654321"}}}}"##,
    )
    .expect("write token override config");
    fs::write(
        temp.path().join("pages/index.tsx"),
        "export default function Home() { return <main class=\"bg-brand\">quiet</main>; }\n",
    )
    .expect("write token override page");

    let build = Command::new(zfb_binary!())
        .arg("build")
        .current_dir(temp.path())
        .output()
        .expect("spawn zfb build for token override fixture");
    let stdout = process_stdout(&build);
    let stderr = process_stderr(&build);
    assert!(
        build.status.success(),
        "build failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stderr.is_empty(),
        "token override should not warn during build:\n{stderr}"
    );
    let built_css = fs::read_to_string(find_build_css(temp.path())).expect("read built CSS");
    assert!(
        built_css.contains("#654321"),
        "host token value missing from build CSS:\n{built_css}"
    );
}

#[test]
fn wind_audit_disabled_generation_succeeds_even_with_error_threshold() {
    let temp = wind_audit_fixture(
        r#"{"wind":false}"#,
        "export default () => <div class=\"rounded-lg md:block\" />;\n",
    );
    let output = run_wind_audit(temp.path(), &["--fail-on", "error"]);
    let stdout = process_stdout(&output);
    let stderr = process_stderr(&output);

    assert!(
        output.status.success(),
        "disabled audit should succeed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("outcome: generation disabled"),
        "unexpected stdout:\n{stdout}"
    );
    assert!(
        stderr.is_empty(),
        "disabled audit should not write to stderr:\n{stderr}"
    );
}

#[test]
fn wind_audit_malformed_manifest_names_its_path_on_stderr() {
    let temp = wind_audit_fixture(
        r#"{"wind":{"spec":1,"manifests":{"widgets":{"path":"./wind-manifest.json"}}}}"#,
        "export default () => <div class=\"block\" />;\n",
    );
    let manifest_path = temp.path().join("wind-manifest.json");
    fs::write(&manifest_path, "{ malformed json\n").expect("write malformed wind manifest");

    let output = run_wind_audit(temp.path(), &[]);
    let stdout = process_stdout(&output);
    let stderr = process_stderr(&output);

    assert!(
        !output.status.success(),
        "malformed manifest should fail\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.is_empty(),
        "manifest loading fails before a report is rendered:\n{stdout}"
    );
    assert!(
        stderr.contains("manifest widgets"),
        "stderr should identify the producer:\n{stderr}"
    );
    assert!(
        stderr.contains(&manifest_path.display().to_string()),
        "stderr should name the malformed manifest path:\n{stderr}"
    );
}

/// One-file wind project for the #3523–#3525 classification contracts.
fn wind_classification_fixture(wind: &str, source: &str) -> TempDir {
    let temp = tempfile::tempdir().expect("create wind classification fixture tempdir");
    fs::write(temp.path().join("package.json"), "{}\n").expect("write project package.json");
    fs::write(temp.path().join("entry.css"), "").expect("write CSS entrypoint");
    fs::write(
        temp.path().join("zfb.config.json"),
        format!(r#"{{"wind":{wind}}}"#),
    )
    .expect("write wind config");
    let path = temp.path().join("src/card.tsx");
    fs::create_dir_all(path.parent().expect("source parent")).expect("create src");
    fs::write(path, source).expect("write source");
    temp
}

/// `(location, text)` for every Wind diagnostic in a `zfb css` error: the
/// framed error with its ` --> ` line, and each `= also: location: text` note.
fn wind_diagnostic_entries(stderr: &str) -> Vec<(String, String)> {
    let lines: Vec<&str> = stderr.lines().collect();
    let mut entries = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if let Some(text) = line.trim_start_matches("✗ ").strip_prefix("error: ") {
            if let Some(location) = lines
                .get(index + 1)
                .and_then(|next| next.trim_start().strip_prefix("--> "))
            {
                entries.push((location.to_string(), text.to_string()));
            }
        } else if let Some(note) = line.trim_start().strip_prefix("= also: ") {
            // `path:line:column: CODE candidate: message`
            let mut parts = note.splitn(4, ':');
            if let (Some(path), Some(line_no), Some(column), Some(text)) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            {
                entries.push((
                    format!("{path}:{line_no}:{column}"),
                    text.trim().to_string(),
                ));
            }
        }
    }
    entries
}

fn run_wind_classification_css(project_root: &Path) -> Output {
    run_css(
        project_root,
        "entry.css",
        "out.css",
        Some("."),
        &["src/**/*.tsx"],
        &["--no-auto-source"],
    )
}

#[test]
fn css_command_bem_reset_only_project_builds() {
    let temp = wind_classification_fixture(
        r#"{"spec":1,"reset":"owned-v1"}"#,
        "export const N = () => <aside class=\"admonition__title card_title block__el--mod flex\" />;\n",
    );
    let output = run_wind_classification_css(temp.path());
    assert_success(&output, "BEM and snake_case authored classes");
    let css = fs::read_to_string(temp.path().join("out.css")).expect("read CSS output");
    assert!(
        css.contains(".flex"),
        "utility beside BEM names is missing:\n{css}"
    );
    for authored in ["admonition__title", "card_title", "block__el--mod"] {
        assert!(!css.contains(authored), "{authored} generated CSS:\n{css}");
    }
}

#[test]
fn css_command_multiline_jsx_classes_match_single_line_output() {
    let multiline = concat!(
        "// 日本語 😀\r\n",
        "export const Probe = () => <div class=\"\r\n",
        "  border-t-[8px]\r\n",
        "  min-w-[30%]\r\n",
        "  -mt-[1px]\r\n",
        "  flex\r\n",
        "\" />;\r\n",
    );
    let single_line = concat!(
        "// 日本語 😀\r\n",
        "export const Probe = () => <div class=\"border-t-[8px] min-w-[30%] -mt-[1px] flex\" />;\r\n",
    );
    let temp = wind_classification_fixture(r#"{"spec":1,"reset":"none","strict":true}"#, multiline);

    let multiline_run = run_css(
        temp.path(),
        "entry.css",
        "multiline.css",
        Some("."),
        &["src/card.tsx"],
        &["--no-auto-source"],
    );
    assert_success(
        &multiline_run,
        "strict CSS compile from multiline JSX class",
    );
    let multiline_css = fs::read(temp.path().join("multiline.css")).expect("read multiline CSS");

    let manifest_flags = [
        "--producer",
        "multiline-jsx-cli-regression",
        "--output",
        "wind-manifest.json",
        "--project-root",
        ".",
        "--no-auto-source",
        "--source",
        "src/card.tsx",
        "--json",
    ];
    let multiline_manifest = run_wind_manifest(temp.path(), &manifest_flags);
    assert_success(
        &multiline_manifest,
        "candidate inventory from multiline JSX class",
    );
    let multiline_inventory: serde_json::Value =
        serde_json::from_slice(&multiline_manifest.stdout).expect("parse multiline manifest JSON");
    assert_eq!(
        multiline_inventory["classification"]["candidates"],
        serde_json::json!(["-mt-[1px]", "border-t-[8px]", "flex", "min-w-[30%]"])
    );

    fs::write(temp.path().join("src/card.tsx"), single_line).expect("write single-line source");
    let single_line_run = run_css(
        temp.path(),
        "entry.css",
        "single-line.css",
        Some("."),
        &["src/card.tsx"],
        &["--no-auto-source"],
    );
    assert_success(
        &single_line_run,
        "strict CSS compile from single-line JSX class",
    );
    let single_line_css =
        fs::read(temp.path().join("single-line.css")).expect("read single-line CSS");
    assert_eq!(
        multiline_css, single_line_css,
        "source line breaks must not change emitted CSS"
    );

    let single_line_manifest = run_wind_manifest(temp.path(), &manifest_flags);
    assert_success(
        &single_line_manifest,
        "candidate inventory from single-line JSX class",
    );
    let single_line_inventory: serde_json::Value =
        serde_json::from_slice(&single_line_manifest.stdout)
            .expect("parse single-line manifest JSON");
    assert_eq!(
        multiline_inventory["classification"]["candidates"],
        single_line_inventory["classification"]["candidates"],
        "multiline and single-line JSX must expose the same exact candidate inventory"
    );

    let css = String::from_utf8(multiline_css).expect("wind output must be UTF-8 CSS");
    for declaration in [
        "border-top-width: 8px;",
        "border-top-style: solid;",
        "min-width: 30%;",
        "margin-top: -1px;",
        "display: flex;",
    ] {
        assert!(
            css.contains(declaration),
            "{declaration} missing from emitted CSS:\n{css}"
        );
    }
}

#[test]
fn css_command_multiline_jsx_invalid_class_keeps_utf8_crlf_source_position() {
    let source = concat!(
        "// 日本語 😀\r\n",
        "export const Probe = () => <div class=\"\r\n",
        "  flex\r\n",
        "  rounded-missing\r\n",
        "\" />;\r\n",
    );
    let temp = wind_classification_fixture(r#"{"spec":1,"reset":"none","strict":true}"#, source);
    let output = run_css(
        temp.path(),
        "entry.css",
        "out.css",
        Some("."),
        &["src/card.tsx"],
        &["--no-auto-source"],
    );
    assert_failure(
        &output,
        "strict CSS compile with an invalid multiline JSX class",
    );

    let candidate = "rounded-missing";
    let byte_offset = source.find(candidate).expect("candidate byte offset");
    let before = &source[..byte_offset];
    let line = before.matches('\n').count() + 1;
    let line_start = before.rfind('\n').map_or(0, |at| at + 1);
    let byte_column = byte_offset - line_start + 1;
    let stderr = process_stderr(&output);
    // The line is ASCII, so the frame's character column is the byte column.
    assert!(
        wind_diagnostic_entries(&stderr)
            .iter()
            .any(|(location, text)| {
                location.ends_with(&format!("card.tsx:{line}:{byte_column}"))
                    && text.starts_with(&format!("ZW006 {candidate}:"))
            }),
        "CSS diagnostic must preserve the source byte line and column:\n{stderr}"
    );

    let audit = run_wind_audit(temp.path(), &["--json"]);
    assert_success(
        &audit,
        "default wind audit returns diagnostics without failing",
    );
    let audit_json: serde_json::Value = serde_json::from_slice(&audit.stdout)
        .unwrap_or_else(|error| panic!("{error}:\n{}", process_stdout(&audit)));
    let diagnostics = audit_json["report"]["diagnostics"]
        .as_array()
        .expect("audit JSON diagnostics");
    let candidate_diagnostics: Vec<_> = diagnostics
        .iter()
        .filter(|diagnostic| diagnostic["candidate"] == candidate)
        .collect();
    assert_eq!(candidate_diagnostics.len(), 1, "{audit_json}");
    let diagnostic = candidate_diagnostics[0];
    assert_eq!(diagnostic["code"], "ZW006");
    let origin = &diagnostic["origin"];
    assert_eq!(origin["byteOffset"], byte_offset);
    assert_eq!(origin["line"], line);
    assert_eq!(origin["byteColumn"], byte_column);
    assert_eq!(origin["byteLength"], candidate.len());
    assert_eq!(origin["positionKind"], "class");
    assert_eq!(origin["kind"], "source");
    let source_id = origin["sourceId"]
        .as_str()
        .filter(|source_id| !source_id.is_empty())
        .expect("source origin has a nonempty opaque identity");

    let repeated_audit = run_wind_audit(temp.path(), &["--json"]);
    assert_success(
        &repeated_audit,
        "repeated default wind audit returns diagnostics without failing",
    );
    let repeated_json: serde_json::Value = serde_json::from_slice(&repeated_audit.stdout)
        .unwrap_or_else(|error| panic!("{error}:\n{}", process_stdout(&repeated_audit)));
    let repeated_diagnostic = repeated_json["report"]["diagnostics"]
        .as_array()
        .expect("repeated audit JSON diagnostics")
        .iter()
        .find(|diagnostic| diagnostic["candidate"] == candidate)
        .expect("repeated audit preserves the invalid-class diagnostic");
    assert_eq!(repeated_diagnostic["code"], "ZW006");
    assert_eq!(repeated_diagnostic["origin"]["kind"], "source");
    assert_eq!(
        repeated_diagnostic["origin"]["sourceId"], source_id,
        "opaque source identities must remain stable across repeated audits"
    );
}

#[test]
fn css_command_conditional_transform_and_const_aria_fail_with_provenance() {
    let temp = wind_classification_fixture(
        r##"{"spec":1,"tokens":{"spacingUnit":"0.25rem","colors":{"accent":"#06c","muted":"#888","soft":"#eee"}}}"##,
        concat!(
            "const linkClass = \"px-3 aria-[current=page]:bg-soft\";\n",
            "export const B = ({ on }) => (\n",
            "  <button class={`flex border ${on ? \"border-accent ring-2 transform-gpu\" : \"border-muted\"}`}>\n",
            "    <a class={linkClass}>x</a>\n",
            "  </button>\n",
            ");\n",
        ),
    );
    let output = run_wind_classification_css(temp.path());
    assert_failure(&output, "unsupported tokens in proven class expressions");
    let stderr = process_stderr(&output);
    assert!(stderr.contains("ZW004"), "{stderr}");
    // Each diagnostic is either the framed error (`error: CODE candidate: …`
    // with its ` --> location` line) or an `also: location: CODE candidate: …`
    // note; pair every one with its own location.
    let entries = wind_diagnostic_entries(&stderr);
    let location_of = |diagnostic: &str| {
        let found: Vec<_> = entries
            .iter()
            .filter(|(_, text)| text.contains(diagnostic))
            .map(|(location, _)| location.as_str())
            .collect();
        assert_eq!(found.len(), 1, "{diagnostic} reported once:\n{stderr}");
        found[0].to_string()
    };
    assert!(
        location_of("ZW004 transform-gpu: ").ends_with("card.tsx:3:60"),
        "transform-gpu must name its own line:\n{stderr}"
    );
    assert!(
        location_of("ZW004 aria-[current=page]:bg-soft: ").ends_with("card.tsx:1:25"),
        "const aria candidate must name its declaration:\n{stderr}"
    );
    assert_eq!(
        stderr.matches("card.tsx:1:25").count(),
        1,
        "the declaration's location appears once:\n{stderr}"
    );
    assert!(
        !temp.path().join("out.css").exists(),
        "a failed run must not publish CSS"
    );
}

#[test]
fn css_command_foreign_names_warn_by_default_and_fail_under_strict() {
    let source = "export const C = () => <p class=\"float-left flex line-clamp-2 ring-2\" />;\n";
    let temp = wind_classification_fixture(r#"{"spec":1}"#, source);
    let output = run_wind_classification_css(temp.path());
    assert_success(&output, "foreign utility at a class position, default");
    let combined = combined_output(&output);
    assert!(
        combined.contains("ZW014") && combined.contains("float-left"),
        "default run must warn:\n{combined}"
    );
    let css = fs::read_to_string(temp.path().join("out.css")).expect("read CSS output");
    assert!(css.contains(".flex"), "{css}");
    assert!(
        css.contains(".ring-2")
            && css.contains("box-shadow")
            && css.contains(".line-clamp-2")
            && css.contains("-webkit-line-clamp")
            && !combined.contains("ZW014 line-clamp-2:"),
        "{css}\n{combined}"
    );
    assert!(
        !css.contains("float-left"),
        "no CSS for a foreign name:\n{css}"
    );

    let strict = wind_classification_fixture(r#"{"spec":1,"strict":true}"#, source);
    let output = run_wind_classification_css(strict.path());
    assert_failure(&output, "foreign utility at a class position, strict");
    let stderr = process_stderr(&output);
    assert!(
        wind_diagnostic_entries(&stderr)
            .iter()
            .any(|(location, text)| {
                location.ends_with("card.tsx:1:34") && text.starts_with("ZW014 float-left: ")
            }),
        "strict foreign name must keep its location:\n{stderr}"
    );
}

#[test]
fn css_command_unrelated_literals_never_become_strict() {
    let temp = wind_classification_fixture(
        r#"{"spec":1,"strict":true}"#,
        concat!(
            "const unused = \"float-left transform-gpu ring-2\";\n",
            "it(\"renders container contents\", () => {});\n",
            "export const D = () => <div class=\"flex\" />;\n",
        ),
    );
    let output = run_wind_classification_css(temp.path());
    assert_success(&output, "strict mode with unrelated literals");
    let css = fs::read_to_string(temp.path().join("out.css")).expect("read CSS output");
    assert!(css.contains(".flex"), "{css}");
}

fn run_wind_explain_stdin(project_root: &Path, input: &str, flags: &[&str]) -> Output {
    use std::io::Write;
    let mut child = Command::new(zfb_binary!())
        .args(["wind", "explain", "--stdin", "--project-root"])
        .arg(project_root)
        .args(flags)
        .current_dir(project_root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn `zfb wind explain --stdin`");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(input.as_bytes())
        .expect("write candidates");
    child
        .wait_with_output()
        .expect("wait for `zfb wind explain`")
}

#[test]
fn css_command_failures_list_each_location_once_on_stderr() {
    let temp = wind_classification_fixture(
        r#"{"spec":1}"#,
        "// 日本語\r\nexport const A = () => <div class=\"rounded-missing\" />;\r\nexport const B = () => <p class=\"rounded-missing\" />;\r\n",
    );
    let other = temp.path().join("src/other.tsx");
    fs::write(
        &other,
        "export const C = () => <i class=\"rounded-missing\" />;\n",
    )
    .expect("write second source");
    let output = run_wind_classification_css(temp.path());
    assert_failure(&output, "unknown token in two files");
    assert!(
        process_stdout(&output).is_empty(),
        "failures stay off stdout"
    );
    let stderr = process_stderr(&output);
    let locations: Vec<_> = wind_diagnostic_entries(&stderr)
        .into_iter()
        .filter(|(_, text)| text.starts_with("ZW006 rounded-missing: "))
        .map(|(location, _)| location)
        .collect();
    assert_eq!(
        locations.len(),
        3,
        "one diagnostic per distinct occurrence:\n{stderr}"
    );
    assert_eq!(
        stderr.matches("ZW006 rounded-missing: ").count(),
        3,
        "each occurrence printed once:\n{stderr}"
    );
    let column = "export const A = () => <div class=\"".len() + 1;
    let column_b = "export const B = () => <p class=\"".len() + 1;
    let column_c = "export const C = () => <i class=\"".len() + 1;
    for expected in [
        format!("card.tsx:2:{column}"),
        format!("card.tsx:3:{column_b}"),
        format!("other.tsx:1:{column_c}"),
    ] {
        assert_eq!(
            locations.iter().filter(|l| l.ends_with(&expected)).count(),
            1,
            "{expected}:\n{stderr}"
        );
    }
    assert!(
        !stderr.contains("; ZW006"),
        "no semicolon-joined list:\n{stderr}"
    );
}

#[test]
fn css_command_reports_every_forbidden_directive_in_one_run() {
    let temp = tempfile::tempdir().expect("create directive fixture");
    fs::write(temp.path().join("package.json"), "{}\n").expect("write package.json");
    fs::write(
        temp.path().join("entry.css"),
        "@import \"./theme.css\";\n@theme {}\n@theme static {}\n@source \"x\";\n",
    )
    .expect("write entry");
    fs::write(
        temp.path().join("theme.css"),
        ".a { color: red; }\n@apply p-1;\n",
    )
    .expect("write imported stylesheet");
    let output = run_css(temp.path(), "entry.css", "out.css", Some("."), &[], &[]);
    assert_failure(&output, "several forbidden directives");
    let stderr = process_stderr(&output);
    let entries = wind_diagnostic_entries(&stderr);
    for location in [
        "entry.css:2:1",
        "entry.css:3:1",
        "entry.css:4:1",
        "theme.css:2:1",
    ] {
        assert_eq!(
            entries
                .iter()
                .filter(|(at, text)| at.ends_with(location) && text.starts_with("ZW009"))
                .count(),
            1,
            "{location}:\n{stderr}"
        );
    }
}

#[test]
fn wind_audit_json_is_stable_and_severity_never_changes_the_verdict() {
    let temp = wind_audit_fixture(
        r#"{"wind":{"spec":1}}"#,
        "import { h } from \"preact/hooks\";\nexport default () => <div class=\"rounded-missing\" />;\n",
    );
    let full = run_wind_audit(temp.path(), &["--json"]);
    assert!(full.status.success(), "{}", combined_output(&full));
    let stdout = process_stdout(&full);
    let document: serde_json::Value =
        serde_json::from_str(&stdout).unwrap_or_else(|error| panic!("{error}:\n{stdout}"));
    assert_eq!(document["schemaVersion"], 1);
    assert_eq!(document["command"], "audit");
    assert_eq!(document["coverage"]["mode"], "standalone");
    let diagnostic = document["report"]["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|diagnostic| diagnostic["candidate"] == "rounded-missing")
        .expect("diagnostic for the unknown token");
    let origin = &diagnostic["origin"];
    assert_eq!(origin["line"], 2);
    assert!(origin["byteColumn"].as_u64().unwrap() > 1);
    assert!(origin["byteOffset"].as_u64().unwrap() > origin["byteColumn"].as_u64().unwrap());
    assert!(
        !stdout.contains("preact/hooks"),
        "module specifier noise:\n{stdout}"
    );
    assert!(
        !stdout.contains("wind audit plan:"),
        "no prose on stdout:\n{stdout}"
    );
    assert_eq!(run_wind_audit(temp.path(), &["--json"]).stdout, full.stdout);

    for (severity, expected_info) in [("auditInfo", true), ("warning", false), ("error", false)] {
        let filtered = run_wind_audit(temp.path(), &["--json", "--severity", severity]);
        let value: serde_json::Value = serde_json::from_slice(&filtered.stdout).unwrap();
        let has_info = value["report"]["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diagnostic| diagnostic["severity"] == "auditInfo");
        assert!(!has_info || expected_info, "{severity}: {value}");
        let strict = run_wind_audit(temp.path(), &["--fail-on", "error", "--severity", severity]);
        assert!(
            !strict.status.success(),
            "{severity} filter must not hide the verdict"
        );
    }
}

#[test]
fn wind_explain_batch_keeps_order_duplicates_and_leading_dashes() {
    let temp = wind_audit_fixture(r#"{"wind":{"spec":1}}"#, "export default () => null;\n");
    let output = run_wind_explain_stdin(
        temp.path(),
        "block\n\n-mt-px\nblock\nnot-a-utility\n",
        &["--json"],
    );
    assert!(output.status.success(), "{}", combined_output(&output));
    let document: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(document["schemaVersion"], 1);
    let candidates: Vec<_> = document["explanations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|explanation| explanation["candidate"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(candidates, ["block", "-mt-px", "block", "not-a-utility"]);

    let single = Command::new(zfb_binary!())
        .args(["wind", "explain", "--project-root"])
        .arg(temp.path())
        .args(["--", "-mt-px"])
        .output()
        .expect("spawn explain");
    assert!(single.status.success(), "{}", combined_output(&single));
    assert!(process_stdout(&single).contains("-mt-px"));
}

#[test]
fn wind_audit_ignores_viewport_root_links_style_text_and_hidden_inputs() {
    let temp = wind_audit_fixture(
        r#"{"wind":{"spec":1,"reset":"owned-v1"}}"#,
        concat!(
            "import \"../styles/global.css\";\n",
            "export default () => (\n",
            "  <html>\n",
            "    <head>\n",
            "      <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\" />\n",
            "      <style>{`.card { display: flex; }`}</style>\n",
            "    </head>\n",
            "    <body>\n",
            "      <a href=\"/\">Back to checks</a>\n",
            "      <input type=\"hidden\" name=\"token\" />\n",
            "    </body>\n",
            "  </html>\n",
            ");\n",
        ),
    );
    let output = run_wind_audit(temp.path(), &["--json"]);
    assert!(output.status.success(), "{}", combined_output(&output));
    let document: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        document["report"]["diagnostics"],
        serde_json::json!([]),
        "standard markup must not produce audit noise"
    );

    fs::write(temp.path().join("entry.css"), "").expect("write entry");
    let css = run_css(temp.path(), "entry.css", "out.css", Some("."), &[], &[]);
    assert_success(&css, "markup without utilities");
    let emitted = fs::read_to_string(temp.path().join("out.css")).unwrap_or_default();
    for selector in [".flex", ".hidden"] {
        assert!(!emitted.contains(selector), "{selector} leaked:\n{emitted}");
    }
}

#[test]
fn ignored_preview_backticks_have_mdx_tsx_cli_parity() {
    let configured = r#"{"wind":{"sources":{"ignoreAttributes":["html","css"]}}}"#;
    let preview = r#"<Preview html={`<span class="text-sample">Hello</span>`} css={`.text-sample { color:red }`} />"#;
    for (extension, prefix) in [
        ("mdx", "---\ntitle: Demo\n---\n"),
        (
            "tsx",
            "const Preview = (props: unknown) => null;\nexport const example = ",
        ),
    ] {
        let temp = wind_audit_fixture(configured, "");
        fs::write(
            temp.path().join(format!("src/demo.{extension}")),
            format!("{prefix}{preview}\n"),
        )
        .unwrap();
        let config = temp.path().join("zfb.config.json");
        for ignore in [true, false, true] {
            fs::write(&config, if ignore { configured } else { "{}" }).unwrap();
            let output = run_wind_audit(
                temp.path(),
                &[
                    "--config",
                    "zfb.config.json",
                    "--fail-on",
                    "error",
                    "--group",
                ],
            );
            assert_eq!(
                output.status.success(),
                ignore,
                "{extension}, ignore={ignore}: {}",
                combined_output(&output)
            );
            let json = run_wind_audit(temp.path(), &["--json"]);
            let report: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
            let diagnostics = report["report"]["diagnostics"].as_array().unwrap();
            if ignore {
                assert!(diagnostics.is_empty(), "{extension}: {report}");
            } else {
                for (candidate, code) in [("text-sample", "ZW006"), ("color:red", "ZW002")] {
                    assert!(
                        diagnostics
                            .iter()
                            .any(|item| item["candidate"] == candidate && item["code"] == code),
                        "{extension}: {report}"
                    );
                }
            }
        }
    }
}

#[test]
fn ignored_preview_props_keep_real_mdx_css_and_audit_findings() {
    let temp = wind_audit_fixture(
        r#"{"wind":{"spec":1,"sources":{"ignoreAttributes":["css","html","title"]}}}"#,
        "export default () => <div class=\"flex\" />;\n",
    );
    fs::write(
        temp.path().join("src/demo.mdx"),
        r#"---
title: Demo
---
<Preview title="irrelevant" html={`<div class="bg-missing-preview">x</div>`} css={`.demo { color:red }`} />
<div class="flex bg-missing-real">Real content</div>
"#,
    )
    .unwrap();
    let audit = run_wind_audit(temp.path(), &["--json"]);
    assert!(audit.status.success(), "{}", combined_output(&audit));
    let report: serde_json::Value = serde_json::from_slice(&audit.stdout).unwrap();
    let diagnostics = report["report"]["diagnostics"].as_array().unwrap();
    assert!(
        diagnostics
            .iter()
            .any(|item| item["candidate"] == "bg-missing-real"),
        "{report}"
    );
    assert!(
        !diagnostics
            .iter()
            .any(|item| item["candidate"] == "bg-missing-preview"
                || item["candidate"] == "irrelevant"
                || item["candidate"] == "color:red"),
        "{report}"
    );

    fs::write(temp.path().join("entry.css"), "").unwrap();
    let rejected = run_css(temp.path(), "entry.css", "out.css", Some("."), &[], &[]);
    assert_failure(&rejected, "real invalid MDX class");
    let rejection = combined_output(&rejected);
    assert!(
        rejection.contains("ZW006") && rejection.contains("bg-missing-real"),
        "{rejection}"
    );
    fs::write(
        temp.path().join("src/demo.mdx"),
        r#"---
title: Demo
---
<Preview title="irrelevant" html={`<div class="bg-missing-preview">x</div>`} css={`.demo { color:red }`} />
<div class="flex block">Real content</div>
"#,
    )
    .unwrap();
    let css = run_css(temp.path(), "entry.css", "out.css", Some("."), &[], &[]);
    assert_success(&css, "mixed MDX CSS");
    let emitted = fs::read_to_string(temp.path().join("out.css")).unwrap();
    assert!(emitted.contains(".flex"), "{emitted}");
    assert!(emitted.contains(".block"), "{emitted}");
    assert!(!emitted.contains("bg-missing-preview"), "{emitted}");

    fs::create_dir_all(temp.path().join("pages")).unwrap();
    fs::write(
        temp.path().join("pages/index.tsx"),
        "export default () => <main>Host</main>;\n",
    )
    .unwrap();
    let build = || {
        Command::new(zfb_binary!())
            .arg("build")
            .current_dir(temp.path())
            .output()
            .expect("spawn build for ignored MDX preview")
    };
    let built = build();
    assert_success(&built, "build with ignored MDX preview");
    let built_css = fs::read_to_string(find_build_css(temp.path())).unwrap();
    for selector in [".flex", ".block"] {
        assert!(built_css.contains(selector), "{built_css}");
    }
    assert!(!built_css.contains("bg-missing-preview"), "{built_css}");

    let mdx_path = temp.path().join("src/demo.mdx");
    let source = fs::read_to_string(&mdx_path).unwrap();
    fs::write(
        &mdx_path,
        format!("{source}<div class=\"bg-missing-real\" />\n"),
    )
    .unwrap();
    let rejected = build();
    assert_failure(&rejected, "build with real invalid MDX host class");
    let rejection = combined_output(&rejected);
    assert!(
        rejection.contains("ZW006") && rejection.contains("bg-missing-real"),
        "{rejection}"
    );
}

/// A package with no site config or pages, plus a sibling directory holding
/// the zfb config its consumers use (#3531).
fn package_with_external_config_fixture() -> TempDir {
    let temp = tempfile::tempdir().expect("create package fixture");
    let package = temp.path().join("pkg");
    let shared = temp.path().join("shared");
    fs::create_dir_all(package.join("src")).expect("create package src");
    fs::create_dir_all(&shared).expect("create shared config dir");
    fs::write(package.join("package.json"), "{}\n").expect("write package.json");
    fs::write(package.join("entry.css"), "").expect("write CSS entrypoint");
    fs::write(
        package.join("src/a.tsx"),
        "export const A = () => <div class=\"bg-surface p-hsp-sm\" />;\n",
    )
    .expect("write package source");
    fs::write(
        shared.join("zfb.config.json"),
        r##"{"wind":{"spec":1,"tokens":{"colors":{"surface":"#fff"},"spacing":{"hsp-sm":"0.5rem"}},"manifests":{"widgets":{"path":"./widgets.json"}}}}"##,
    )
    .expect("write shared config");
    fs::write(
        shared.join("widgets.json"),
        r#"{"schemaVersion":1,"specVersion":1,"producer":"widgets","candidates":["m-hsp-sm"]}"#,
    )
    .expect("write shared manifest");
    temp
}

#[test]
fn css_command_compiles_a_package_with_an_explicit_config_file() {
    let temp = package_with_external_config_fixture();
    let package = temp.path().join("pkg");

    let without = run_css(
        &package,
        "entry.css",
        "dist/pkg.css",
        Some("."),
        &["src/**/*.tsx"],
        &["--no-auto-source"],
    );
    assert_failure(&without, "package tokens without --config");
    assert!(
        process_stderr(&without).contains("ZW006"),
        "{}",
        combined_output(&without)
    );

    let output = run_css(
        &package,
        "entry.css",
        "dist/pkg.css",
        Some("."),
        &["src/**/*.tsx"],
        &["--no-auto-source", "--config", "../shared/zfb.config.json"],
    );
    assert_success(&output, "package compiled against an explicit config");
    let css = fs::read_to_string(package.join("dist/pkg.css")).expect("read package CSS");
    for selector in [".bg-surface", ".p-hsp-sm", ".m-hsp-sm"] {
        assert!(css.contains(selector), "{selector} missing:\n{css}");
    }
}

#[test]
fn wind_explain_and_audit_load_an_explicit_config_file() {
    use std::io::Write;
    let temp = package_with_external_config_fixture();
    let package = temp.path().join("pkg");

    let mut child = Command::new(zfb_binary!())
        .args([
            "wind",
            "explain",
            "--stdin",
            "--json",
            "--config",
            "../shared/zfb.config.json",
        ])
        .current_dir(&package)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn `zfb wind explain --config`");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(b"bg-surface\np-hsp-sm\nrounded-missing\n")
        .expect("write candidates");
    let output = child.wait_with_output().expect("wait for explain");
    assert!(output.status.success(), "{}", combined_output(&output));
    let document: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let outcomes: Vec<_> = document["explanations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|explanation| explanation["outcome"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        outcomes,
        ["resolved_utility", "resolved_utility", "invalid"]
    );

    let audit = Command::new(zfb_binary!())
        .args([
            "wind",
            "audit",
            "--json",
            "--project-root",
            ".",
            "--config",
            "../shared/zfb.config.json",
            "--fail-on",
            "error",
        ])
        .current_dir(&package)
        .output()
        .expect("spawn `zfb wind audit --config`");
    assert!(audit.status.success(), "{}", combined_output(&audit));
    let document: serde_json::Value = serde_json::from_slice(&audit.stdout).unwrap();
    let manifests = document["coverage"]["manifests"].to_string();
    assert!(manifests.contains("widgets"), "{manifests}");
}

fn run_wind_manifest(package: &Path, flags: &[&str]) -> Output {
    Command::new(zfb_binary!())
        .args(["wind", "manifest"])
        .args(flags)
        .current_dir(package)
        .output()
        .expect("spawn `zfb wind manifest`")
}

const MANIFEST_FLAGS: &[&str] = &[
    "--producer",
    "ui",
    "--output",
    "dist/wind.json",
    "--config",
    "../shared/zfb.config.json",
    "--project-root",
    ".",
    "--no-auto-source",
    "--source",
    "src/**/*.tsx",
];

#[test]
fn wind_manifest_is_deterministic_and_keeps_only_resolved_candidates() {
    let temp = package_with_external_config_fixture();
    let package = temp.path().join("pkg");
    let shared = temp.path().join("shared");
    fs::write(
        shared.join("zfb.config.json"),
        r##"{"wind":{"spec":1,"tokens":{"colors":{"surface":"#fff"},"spacing":{"hsp-sm":"0.5rem"}},"authoredClasses":{"widget":true},"safelist":{"app":["m-hsp-sm"]},"manifests":{"widgets":{"path":"./widgets.json"}}}}"##,
    )
    .expect("write shared config");
    fs::write(
        package.join("src/a.tsx"),
        concat!(
            "const tone = \"bg-missing\";\n",
            "export const A = () => <div class=\"widget group p-hsp-sm bg-surface hello flex flex\" />;\n",
        ),
    )
    .expect("write package source");

    let first = run_wind_manifest(&package, MANIFEST_FLAGS);
    assert!(first.status.success(), "{}", combined_output(&first));
    let bytes = fs::read(package.join("dist/wind.json")).expect("read manifest");
    let second = run_wind_manifest(&package, MANIFEST_FLAGS);
    assert!(second.status.success(), "{}", combined_output(&second));
    assert_eq!(
        fs::read(package.join("dist/wind.json")).expect("reread manifest"),
        bytes,
        "repeated runs must write identical bytes"
    );
    let document: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        document,
        serde_json::json!({
            "schemaVersion": 1,
            "specVersion": 1,
            "producer": "ui",
            "candidates": ["bg-surface", "flex", "group", "p-hsp-sm"],
        })
    );
    let report = process_stdout(&first);
    assert!(
        report.contains("wind manifest plan: standalone"),
        "{report}"
    );
    assert!(
        report.contains("wind manifest ui: 4 candidates (1 markers)"),
        "{report}"
    );
    assert!(
        report.contains("excluded 1 authored classes, 1 ordinary words, 1 low-confidence words"),
        "{report}"
    );

    let json = run_wind_manifest(&package, &[MANIFEST_FLAGS, &["--json"]].concat());
    assert!(json.status.success(), "{}", combined_output(&json));
    let report: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(report["command"], "manifest");
    assert_eq!(report["written"], true);
    assert_eq!(
        report["classification"]["ordinaryClasses"][0]["candidate"],
        "hello"
    );
    assert_eq!(
        report["classification"]["authoredClasses"][0]["candidate"],
        "widget"
    );
    assert!(report["coverage"]["manifests"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn wind_manifest_class_position_invalid_fails_and_preserves_previous_output() {
    let temp = package_with_external_config_fixture();
    let package = temp.path().join("pkg");
    let output = package.join("dist/wind.json");
    fs::create_dir_all(output.parent().unwrap()).unwrap();
    fs::write(&output, "previous\n").unwrap();
    fs::write(
        package.join("src/a.tsx"),
        "export const A = () => <div class=\"bg-surface bg-missing\" />;\n",
    )
    .expect("write package source");

    let result = run_wind_manifest(&package, MANIFEST_FLAGS);
    assert_failure(&result, "class-position invalid candidate");
    let stdout = process_stdout(&result);
    assert!(
        stdout.lines().any(|line| line.contains("error ")
            && line.contains("a.tsx:1:")
            && line.contains("bg-missing")),
        "{stdout}"
    );
    assert!(process_stderr(&result).contains("was not written"));
    assert_eq!(fs::read_to_string(&output).unwrap(), "previous\n");

    let empty = tempfile::tempdir().unwrap();
    fs::write(
        empty.path().join("zfb.config.json"),
        r#"{"wind":{"spec":1}}"#,
    )
    .unwrap();
    let config = empty.path().join("zfb.config.json");
    let no_tokens = run_wind_manifest(
        &package,
        &[
            "--producer",
            "ui",
            "--output",
            "dist/wind.json",
            "--config",
            config.to_str().unwrap(),
            "--project-root",
            ".",
            "--no-auto-source",
            "--source",
            "src/**/*.tsx",
        ],
    );
    assert_failure(&no_tokens, "token utilities without tokens");
    assert!(process_stdout(&no_tokens).contains("bg-surface"));
    assert_eq!(fs::read_to_string(&output).unwrap(), "previous\n");
}

#[test]
fn wind_manifest_rejects_invalid_producer_and_ignores_its_previous_output() {
    let temp = package_with_external_config_fixture();
    let package = temp.path().join("pkg");
    let mut flags = MANIFEST_FLAGS.to_vec();
    flags[1] = "bad producer";
    let invalid = run_wind_manifest(&package, &flags);
    assert_failure(&invalid, "invalid producer id");
    assert!(process_stderr(&invalid).contains("invalid --producer"));
    assert!(!package.join("dist/wind.json").exists());

    // The package declares its own previous output; a stale or invalid file
    // there must neither fail the run nor feed it.
    let shared = temp.path().join("shared");
    fs::write(
        shared.join("zfb.config.json"),
        r##"{"wind":{"spec":1,"tokens":{"colors":{"surface":"#fff"},"spacing":{"hsp-sm":"0.5rem"}},"manifests":{"ui":{"path":"../pkg/dist/wind.json"}}}}"##,
    )
    .unwrap();
    fs::create_dir_all(package.join("dist")).unwrap();
    fs::write(
        package.join("dist/wind.json"),
        r#"{"schemaVersion":2,"candidates":["stale-entry"]}"#,
    )
    .unwrap();
    let output = run_wind_manifest(&package, MANIFEST_FLAGS);
    assert!(output.status.success(), "{}", combined_output(&output));
    let document: serde_json::Value =
        serde_json::from_slice(&fs::read(package.join("dist/wind.json")).unwrap()).unwrap();
    assert_eq!(
        document["candidates"],
        serde_json::json!(["bg-surface", "p-hsp-sm"])
    );
}

/// A package with no site config or pages: its styles compile against
/// `wind.config.json`, and its preset ships the same tokens plus a manifest
/// path relative to the package (#3533).
fn wind_library_fixture(root: &Path) -> PathBuf {
    let library = root.join("library");
    fs::create_dir_all(library.join("src")).expect("create library src");
    fs::create_dir_all(library.join("dist")).expect("create library dist");
    fs::write(
        library.join("package.json"),
        r#"{
  "name": "@fixture/wind-ui",
  "version": "1.0.0",
  "type": "module",
  "files": ["dist", "preset.mjs"],
  "exports": {
    "./ui.css": "./dist/ui.css",
    "./wind.json": "./dist/wind.json",
    "./preset": "./preset.mjs"
  }
}
"#,
    )
    .expect("write library package.json");
    let tokens =
        r##"{"colors":{"surface":"#fff","accent":"#2563eb"},"spacing":{"hsp-sm":"0.5rem"}}"##;
    fs::write(
        library.join("wind.config.json"),
        format!(r#"{{"wind":{{"spec":1,"tokens":{tokens},"authoredClasses":{{"card":true}}}}}}"#),
    )
    .expect("write library wind config");
    fs::write(
        library.join("preset.mjs"),
        format!(
            "import {{ definePreset }} from \"zfb/config\";\n\nexport default definePreset(\"@fixture/wind-ui\", {{\n  wind: {{\n    tokens: {tokens},\n    authoredClasses: {{ card: true }},\n    manifests: {{ \"wind-ui\": {{ path: \"./dist/wind.json\" }} }},\n  }},\n}});\n"
        ),
    )
    .expect("write library preset");
    fs::write(
        library.join("src/card.tsx"),
        "export const Card = () => <div class=\"card group bg-surface p-hsp-sm hover:bg-accent\" />;\n",
    )
    .expect("write library component");
    fs::write(
        library.join("src/styles.css"),
        ".card { border: 1px solid var(--zw-color-accent); }\n",
    )
    .expect("write library stylesheet");
    // A stale build artifact under the default outDir: scanning it would
    // fail the manifest on an unknown token.
    fs::write(
        library.join("dist/legacy.tsx"),
        "export const Legacy = () => <div class=\"bg-retired\" />;\n",
    )
    .expect("write stale dist source");
    library
}

#[test]
fn wind_library_manifest_reaches_a_packed_consumer() {
    let npm_executable = if cfg!(windows) { "npm.cmd" } else { "npm" };
    let npm = Command::new(npm_executable)
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success());
    if !npm {
        zfb_test_utils::skip_or_fail("wind_library_consumer", "npm is unavailable");
        return;
    }
    let temp = tempfile::Builder::new()
        .prefix("zfb packed consumer with spaces ")
        .tempdir()
        .expect("create library tempdir");
    let root = temp.path().canonicalize().expect("canonical tempdir");
    let library = wind_library_fixture(&root);
    let library_flags = ["--config", "wind.config.json", "--source", "**/*.tsx"];

    let css = run_css(
        &library,
        "src/styles.css",
        "dist/ui.css",
        None,
        &[],
        &library_flags,
    );
    assert_success(&css, "library CSS with an explicit config");
    let library_css = fs::read_to_string(library.join("dist/ui.css")).expect("read library CSS");
    for needle in [".bg-surface", ".p-hsp-sm", ".card"] {
        assert!(library_css.contains(needle), "{needle}:\n{library_css}");
    }
    assert!(!library_css.contains("bg-retired"), "{library_css}");

    let manifest = run_wind_manifest(
        &library,
        &[
            &["--producer", "wind-ui", "--output", "dist/wind.json"][..],
            &library_flags[..],
        ]
        .concat(),
    );
    assert!(manifest.status.success(), "{}", combined_output(&manifest));
    assert!(
        process_stderr(&manifest).contains("ZW010"),
        "the stale dist/ match is reported as excluded:\n{}",
        combined_output(&manifest)
    );
    let document: serde_json::Value =
        serde_json::from_slice(&fs::read(library.join("dist/wind.json")).unwrap()).unwrap();
    assert_eq!(
        document["candidates"],
        serde_json::json!(["bg-surface", "group", "hover:bg-accent", "p-hsp-sm"])
    );

    fs::remove_file(library.join("dist/legacy.tsx")).expect("drop stale source before packing");
    let tarballs = root.join("tarballs");
    fs::create_dir_all(&tarballs).unwrap();
    let packed = Command::new(npm_executable)
        .args(["pack", "--ignore-scripts", "--pack-destination"])
        .arg(&tarballs)
        .current_dir(&library)
        .output()
        .expect("spawn npm pack");
    assert!(packed.status.success(), "{}", combined_output(&packed));
    let tarball = fs::read_dir(&tarballs)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "tgz"))
        .expect("npm pack created a tarball");

    let consumer = root.join("consumer");
    fs::create_dir_all(consumer.join("src")).unwrap();
    fs::write(
        consumer.join("package.json"),
        r#"{"name":"consumer","private":true,"type":"module"}"#,
    )
    .unwrap();
    let installed = Command::new(npm_executable)
        .args([
            "install",
            "--offline",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
            "--no-save",
            "--package-lock=false",
        ])
        // npm treats a canonical Windows verbatim path as a malformed file URL.
        // Keep the known sibling path relative and pass it as one argument.
        .arg(Path::new("../tarballs").join(tarball.file_name().expect("tarball filename")))
        .current_dir(&consumer)
        .output()
        .expect("spawn npm install");
    assert!(
        installed.status.success(),
        "{}",
        combined_output(&installed)
    );
    fs::write(
        consumer.join("zfb.config.ts"),
        "import { defineConfig } from \"zfb/config\";\nimport ui from \"@fixture/wind-ui/preset\";\n\nexport default defineConfig({ presets: [ui] });\n",
    )
    .unwrap();
    fs::write(consumer.join("entry.css"), "").unwrap();
    fs::write(
        consumer.join("with-ui.css"),
        "@import \"@fixture/wind-ui/ui.css\";\n",
    )
    .unwrap();
    fs::write(
        consumer.join("src/app.tsx"),
        "export const App = () => <main class=\"flex\" />;\n",
    )
    .unwrap();
    let consumer_css = |input: &str| {
        Command::new(zfb_binary!())
            .args(["css", "--input", input, "--output", "dist/app.css"])
            .args(["--no-auto-source", "--source", "src/**/*.tsx"])
            .current_dir(&consumer)
            .output()
            .expect("spawn consumer `zfb css`")
    };
    // No authored CSS from the package: every package utility here comes
    // from the manifest the installed preset declares.
    let output = consumer_css("entry.css");
    assert_success(&output, "consumer CSS through the installed preset");
    let emitted = fs::read_to_string(consumer.join("dist/app.css")).unwrap();
    for needle in [".flex", ".bg-surface", ".p-hsp-sm", "hover\\:bg-accent"] {
        assert!(emitted.contains(needle), "{needle} missing:\n{emitted}");
    }
    assert!(!emitted.contains(".card"), "{emitted}");

    let output = consumer_css("with-ui.css");
    assert_success(&output, "consumer importing the package stylesheet export");
    let emitted = fs::read_to_string(consumer.join("dist/app.css")).unwrap();
    assert!(
        emitted.contains("var(--zw-color-accent)"),
        "the exported ui.css is imported:\n{emitted}"
    );

    // The token contract: the same manifest without the preset's tokens fails
    // the consumer on its manifest entries instead of dropping them.
    fs::remove_file(consumer.join("zfb.config.ts")).unwrap();
    fs::write(
        consumer.join("zfb.config.json"),
        r#"{"wind":{"spec":1,"manifests":{"wind-ui":{"path":"@fixture/wind-ui/wind.json"}}}}"#,
    )
    .unwrap();
    let no_tokens = run_css(
        &consumer,
        "entry.css",
        "dist/app.css",
        None,
        &["src/**/*.tsx"],
        &["--no-auto-source"],
    );
    assert_failure(&no_tokens, "consumer without the package's tokens");
    let stderr = process_stderr(&no_tokens);
    assert!(stderr.contains("ZW006"), "{stderr}");
    assert!(stderr.contains("manifest wind-ui"), "{stderr}");
}

#[test]
fn wind_collision_warnings_are_nonfatal_in_strict_css_and_opt_in_audit_failures() {
    let temp = wind_classification_fixture(
        r#"{"spec":1,"strict":true,"tokens":{"colors":{"center":"green"},"fontFamilies":{"brand":"Arial"},"fontWeights":{"brand":"600"}}}"#,
        "export const Card = () => <div class=\"text-center text-center\" />;\n",
    );
    let css = run_wind_classification_css(temp.path());
    assert_success(&css, "collision in strict CSS");
    let stderr = process_stderr(&css);
    assert_eq!(stderr.matches("ZW017").count(), 1, "{stderr}");
    assert!(stderr.contains("card.tsx:1:"), "{stderr}");
    assert!(!stderr.contains("ZW018"));
    assert!(!process_stdout(&css).contains("ZW017"));
    let explained = run_wind_explain(temp.path(), "font-brand", &["--json"]);
    assert_success(&explained, "collision explain");
    let explanation: serde_json::Value = serde_json::from_slice(&explained.stdout).unwrap();
    assert_eq!(explanation["schemaVersion"], 1);
    assert_eq!(
        explanation["explanations"][0]["diagnostics"][0]["collision"]["ignored"][0]["token"],
        "fontWeights.brand"
    );
    let audit = run_wind_audit(temp.path(), &["--json", "--fail-on", "error"]);
    assert_success(&audit, "collision audit at error threshold");
    let failed = run_wind_audit(temp.path(), &["--json", "--fail-on", "warning"]);
    assert_failure(&failed, "collision audit at warning threshold");
    assert_eq!(failed.stdout, audit.stdout);
    assert!(process_stderr(&failed).contains("--fail-on warning"));
    let document: serde_json::Value = serde_json::from_slice(&audit.stdout).unwrap();
    let rows = document["report"]["diagnostics"].as_array().unwrap();
    let detail = |code: &str| &rows.iter().find(|d| d["code"] == code).unwrap()["collision"];
    assert_eq!(detail("ZW017")["usageCount"], 2);
    assert_eq!(detail("ZW018")["potential"], true);
}
