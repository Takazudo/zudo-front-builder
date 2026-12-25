//! The lines a successful `zfb build` ends with (#5344): the output folder,
//! page count, output size, number of warnings and the next command.
//! 10.1.0 printed only `✓ N pages built in X.XXs`.
//!
//! Runs real `zfb build` processes without the cross-binary flock, so the
//! binary is in nextest's `e2e-heavy-unlocked` group.

use std::fs;
use std::path::Path;
use std::process::Command;

use zfb_test_utils::zfb_binary;

const PAGE: &str = "export default function P() { return <html><head><title>t</title></head><body><p>hi</p></body></html>; }\n";

fn project(with_warning: bool) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("pages")).unwrap();
    fs::write(root.join("pages/index.tsx"), PAGE).unwrap();
    fs::write(root.join("pages/about.tsx"), PAGE).unwrap();
    fs::create_dir_all(root.join("content/docs")).unwrap();
    fs::write(
        root.join("content/docs/source.mdx"),
        "---\ntitle: Source\n---\n\n## Real\n\nBody.\n",
    )
    .unwrap();
    if with_warning {
        // Collections load whether or not a page reads them, and a data file
        // in one is skipped with a ZB007 warning.
        fs::write(root.join("content/docs/data.yaml"), "a: 1\n").unwrap();
    }
    fs::write(
        root.join("zfb.config.json"),
        r#"{"wind":false,"collections":[{"name":"docs","path":"content/docs"}]}"#,
    )
    .unwrap();
    dir
}

struct Run {
    stdout: String,
    stderr: String,
}

/// `zfb build <args>` in `root`; `None` on a binary built without V8.
fn build(root: &Path, args: &[&str], user_agent: Option<&str>) -> Option<Run> {
    let mut command = Command::new(zfb_binary!());
    command
        .arg("build")
        .args(args)
        .current_dir(root)
        .env("NO_COLOR", "1")
        .env_remove("npm_config_user_agent");
    if let Some(agent) = user_agent {
        command.env("npm_config_user_agent", agent);
    }
    let output = command.output().unwrap();
    let run = Run {
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    };
    if run.stderr.contains("direct-v8 = off") {
        return None;
    }
    assert!(
        output.status.success(),
        "build failed\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    Some(run)
}

/// The last two stdout lines: the `✓ Built …` headline and `  Next: …`.
fn ending(run: &Run) -> (String, String) {
    let lines: Vec<&str> = run.stdout.lines().collect();
    let [.., headline, next] = lines[..] else {
        panic!("no ending in\n{}", run.stdout);
    };
    (headline.to_owned(), next.to_owned())
}

fn dir_bytes(dir: &Path) -> u64 {
    let mut total = 0;
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            total += dir_bytes(&entry.path());
        } else if kind.is_file() {
            total += entry.metadata().unwrap().len();
        }
    }
    total
}

fn printed_warnings(stderr: &str) -> usize {
    stderr
        .lines()
        .filter(|line| line.starts_with("zfb warn:") || line.starts_with('⚠'))
        .count()
}

#[test]
fn a_clean_build_names_folder_pages_size_and_the_preview_command() {
    let dir = project(false);
    let Some(run) = build(dir.path(), &[], None) else {
        return;
    };
    let (headline, next) = ending(&run);
    let sep = std::path::MAIN_SEPARATOR;
    let prefix = format!("✓ Built 2 pages into dist{sep} in ");
    assert!(headline.starts_with(&prefix), "{headline}");
    assert!(headline.ends_with(", no warnings)"), "{headline}");
    assert_eq!(printed_warnings(&run.stderr), 0, "{}", run.stderr);
    let bytes = dir_bytes(&dir.path().join("dist"));
    assert!(bytes > 0);
    let size = headline
        .split_once(" (")
        .and_then(|(_, rest)| rest.split_once(", "))
        .map(|(size, _)| size.to_owned())
        .unwrap();
    let unit_ok = if bytes < 1000 {
        size == format!("{bytes} B")
    } else {
        size.ends_with(" KB") || size.ends_with(" MB")
    };
    assert!(unit_ok, "size {size:?} for {bytes} bytes: {headline}");
    assert_eq!(next, "  Next: zfb preview");
}

#[test]
fn warnings_are_counted_as_printed() {
    let dir = project(true);
    let Some(run) = build(dir.path(), &[], None) else {
        return;
    };
    let (headline, _) = ending(&run);
    let printed = printed_warnings(&run.stderr);
    assert!(
        printed >= 1,
        "the skipped data file must warn\n{}",
        run.stderr
    );
    let expected = if printed == 1 {
        ", 1 warning)".to_owned()
    } else {
        format!(", {printed} warnings)")
    };
    assert!(headline.ends_with(&expected), "{headline}\n{}", run.stderr);
}

#[test]
fn next_command_follows_the_package_manager_and_outdir() {
    let dir = project(false);
    fs::write(
        dir.path().join("package.json"),
        r#"{"private":true,"scripts":{"build":"zfb build","preview":"zfb preview"}}"#,
    )
    .unwrap();
    let Some(run) = build(dir.path(), &[], Some("npm/11.6.0 node/v24.11.0 linux x64")) else {
        return;
    };
    assert_eq!(ending(&run).1, "  Next: npm run preview");

    let run = build(
        dir.path(),
        &["--outdir", "out"],
        Some("pnpm/12.26.0 npm/? node/v24.11.0 linux x64"),
    )
    .unwrap();
    let (headline, next) = ending(&run);
    let sep = std::path::MAIN_SEPARATOR;
    assert!(
        headline.contains(&format!(" into out{sep} in ")),
        "{headline}"
    );
    assert_eq!(next, "  Next: pnpm preview --outdir out");
}
