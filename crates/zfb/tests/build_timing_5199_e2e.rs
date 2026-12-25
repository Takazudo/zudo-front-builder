//! `zfb build --timing` on a real project with one plugin (#5199, ask 1).
//!
//! The flag prints a phase table and the time each plugin spent in each
//! hook. The plugin's `preBuild` waits 350 ms (a Node timer can fire a
//! little early), so its row and the `plugin-pre-build` phase must each be
//! at least 0.3 s. Without the flag the build prints no table, and both
//! builds write the same `dist/`.
//!
//! Runs real `zfb build` processes without the cross-binary flock, so the
//! binary is in nextest's `e2e-heavy-unlocked` group.
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

use zfb_test_utils::zfb_binary;

const PLUGIN: &str = r#"export default {
  name: "demo",
  setup(ctx) {
    ctx.addVirtualModule("virtual:data", () => "export default 'from-plugin';");
  },
  async preBuild() {
    await new Promise((resolve) => setTimeout(resolve, 350));
  },
  postBuild() {},
};
"#;

const PAGE: &str = "import data from \"virtual:data\";\nexport default function P() { return <html><head><title>t</title></head><body>{data}</body></html>; }\n";

fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("pages")).unwrap();
    fs::write(root.join("pages/index.tsx"), PAGE).unwrap();
    fs::write(
        root.join("zfb.config.json"),
        r#"{"plugins":[{"name":"./plugin.mjs"}]}"#,
    )
    .unwrap();
    fs::write(root.join("plugin.mjs"), PLUGIN).unwrap();
    dir
}

struct Run {
    stdout: String,
    stderr: String,
}

/// `zfb build [--timing]` in `root`; `None` on a binary built without V8.
fn build(root: &Path, timing: bool) -> Option<Run> {
    let mut command = Command::new(zfb_binary!());
    command.arg("build");
    if timing {
        command.arg("--timing");
    }
    let output = command
        .current_dir(root)
        .env("NO_COLOR", "1")
        .env_remove("ZFB_BUILD_TIMING")
        .output()
        .unwrap();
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

fn tree(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(current) = pending.pop() {
        for entry in fs::read_dir(&current).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                let relative = path
                    .strip_prefix(dir)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                files.insert(relative, fs::read(&path).unwrap());
            }
        }
    }
    files
}

/// Seconds in a `0.123s` cell.
fn seconds(cell: &str) -> f64 {
    cell.strip_suffix('s')
        .and_then(|value| value.parse().ok())
        .unwrap_or_else(|| panic!("not a time: {cell:?}"))
}

/// The table's lines, from `build timing:` to the end of stderr.
fn table(stderr: &str) -> Vec<&str> {
    let start = stderr
        .find("build timing:")
        .unwrap_or_else(|| panic!("no timing table in\n{stderr}"));
    stderr[start..].lines().collect()
}

#[test]
fn timing_flag_prints_phases_and_plugin_hooks_and_changes_nothing_else() {
    let plain_dir = project();
    let Some(plain) = build(plain_dir.path(), false) else {
        return;
    };
    let timed_dir = project();
    let timed = build(timed_dir.path(), true).expect("V8 build");

    assert!(
        !plain.stderr.contains("build timing:") && !plain.stderr.contains("[zfb-build-timing]"),
        "{}",
        plain.stderr
    );
    assert!(
        !timed.stderr.contains("[zfb-build-timing]"),
        "{}",
        timed.stderr
    );
    let summary = |stdout: &str| {
        stdout
            .lines()
            // Drop the elapsed time (`0.59s`); the rest of the summary, the
            // output size and the warning count included, must not change.
            .map(|line| {
                line.split_whitespace()
                    .filter(|word| {
                        !word
                            .strip_suffix('s')
                            .is_some_and(|n| n.parse::<f64>().is_ok())
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(summary(&plain.stdout), summary(&timed.stdout));
    assert_eq!(
        tree(&plain_dir.path().join("dist")),
        tree(&timed_dir.path().join("dist"))
    );

    let lines = table(&timed.stderr);
    let rows: Vec<Vec<&str>> = lines
        .iter()
        .map(|line| line.split_whitespace().collect())
        .collect();
    let phase_end = lines.iter().position(|line| line.is_empty()).unwrap();
    let phases: Vec<&str> = rows[2..phase_end].iter().map(|row| row[0]).collect();
    for expected in [
        "config-load",
        "plugin-host-spawn",
        "plugin-setup",
        "plugin-pre-build",
        "content-snapshot",
        "render-bundle",
        "v8-boot-and-render",
        "production-assets",
        "css",
        "html-post-processing",
        "plugin-post-build",
        "other",
        "total",
    ] {
        assert!(
            phases.contains(&expected),
            "missing {expected}\n{}",
            timed.stderr
        );
    }
    let order: Vec<usize> = [
        "plugin-setup",
        "plugin-pre-build",
        "plugin-post-build",
        "total",
    ]
    .iter()
    .map(|name| phases.iter().position(|phase| phase == name).unwrap())
    .collect();
    assert!(order.windows(2).all(|w| w[0] < w[1]), "{}", timed.stderr);
    let pre_build = &rows[2 + phases
        .iter()
        .position(|p| *p == "plugin-pre-build")
        .unwrap()];
    assert!(seconds(pre_build[1]) >= 0.3, "{}", timed.stderr);
    let css = lines
        .iter()
        .find(|line| line.trim_start().starts_with("css "))
        .unwrap();
    assert!(
        css.starts_with("    css"),
        "css is nested under production-assets\n{}",
        timed.stderr
    );

    // perf-2: the HTML passes after render are a top-level row of their own.
    let post = lines
        .iter()
        .find(|line| line.trim_start().starts_with("html-post-processing "))
        .unwrap();
    assert!(
        post.starts_with("  html-post-processing"),
        "html-post-processing is top level\n{}",
        timed.stderr
    );

    assert_eq!(lines[phase_end + 1], "plugin hooks:", "{}", timed.stderr);
    assert_eq!(
        rows[phase_end + 2],
        ["plugin", "hook", "calls", "time"],
        "{}",
        timed.stderr
    );
    let hooks: Vec<(String, &str)> = lines[phase_end + 3..]
        .iter()
        .map(|line| {
            let cells: Vec<&str> = line.split_whitespace().collect();
            let (time, rest) = cells.split_last().unwrap();
            let (calls, names) = rest.split_last().unwrap();
            let _ = seconds(time);
            (names.join(" "), *calls)
        })
        .collect();
    assert_eq!(
        hooks,
        [
            ("demo init".to_owned(), "1"),
            ("demo setup".to_owned(), "1"),
            ("demo virtual module \"virtual:data\"".to_owned(), "1"),
            ("demo preBuild".to_owned(), "1"),
            ("demo postBuild".to_owned(), "1"),
        ],
        "{}",
        timed.stderr
    );
    let pre_build_hook = lines[phase_end + 3..]
        .iter()
        .find(|line| line.contains(" preBuild "))
        .unwrap();
    assert!(
        seconds(pre_build_hook.split_whitespace().last().unwrap()) >= 0.3,
        "{}",
        timed.stderr
    );
}
