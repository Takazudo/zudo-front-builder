//! Real `zfb build` processes with one failing plugin per hook (#5196).
//!
//! An expected user error (an error carrying the registered
//! `Symbol.for("zfb.pluginUserError")` brand) prints its message and the
//! location the plugin gave, without a stack. Any other throw is a bug in
//! the plugin: the plugin, the hook and the message once, located at the
//! plugin's first stack frame, with only the plugin's own frames below.
//! Each failure adds one `error` record to `--warnings-json`.
//!
//! Also one case per plugin host fix: plugin and child-process writes to
//! stdout, a plugin that cannot be loaded, `process.exit()` and late
//! throws, and a misspelled hook name.
//!
//! Runs real `zfb build` processes without the cross-binary flock, so the
//! binary is in nextest's `e2e-heavy-unlocked` group.
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::{json, Value};
use zfb_test_utils::zfb_binary;

const PAGE: &str =
    "export default function P() { return <html><head><title>t</title></head><body>x</body></html>; }\n";

const BRAND: &str = "const BRAND = Symbol.for(\"zfb.pluginUserError\");\n";

fn project(plugin: &str, extra: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("pages")).unwrap();
    fs::write(root.join("pages/index.tsx"), PAGE).unwrap();
    fs::write(
        root.join("zfb.config.json"),
        r#"{"plugins":[{"name":"./plugin.mjs"}]}"#,
    )
    .unwrap();
    fs::write(root.join("plugin.mjs"), plugin).unwrap();
    for (path, body) in extra {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    dir
}

struct Run {
    code: i32,
    stderr: String,
    report: Value,
}

/// `zfb build --warnings-json` in `root`, without colour; `None` on a
/// binary built without V8. A hook that never answers fails after 20 s
/// instead of the default 120 s.
fn build(root: &Path) -> Option<Run> {
    let output = Command::new(zfb_binary!())
        .args(["build", "--warnings-json", "report.json"])
        .current_dir(root)
        .env("NO_COLOR", "1")
        .env("ZFB_PLUGIN_HOOK_TIMEOUT", "20")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if stderr.contains("direct-v8 = off") {
        return None;
    }
    let report = serde_json::from_slice(&fs::read(root.join("report.json")).unwrap()).unwrap();
    Some(Run {
        code: output.status.code().unwrap_or(-1),
        stderr,
        report,
    })
}

/// The error block: from the `error:` line to the end of stderr.
fn error_block(stderr: &str) -> String {
    let start = stderr
        .find("error: ")
        .unwrap_or_else(|| panic!("no error in\n{stderr}"));
    let line_start = stderr[..start].rfind('\n').map_or(0, |i| i + 1);
    stderr[line_start..].trim_end().to_string()
}

fn expect_failure(plugin: &str, extra: &[(&str, &str)], block: &str, record: Value) {
    let dir = project(plugin, extra);
    let Some(run) = build(dir.path()) else {
        return;
    };
    assert_eq!(run.code, 1, "exit code\n{}", run.stderr);
    assert_eq!(error_block(&run.stderr), block, "stderr\n{}", run.stderr);
    assert_eq!(run.report["status"], "failed", "{}", run.report);
    assert_eq!(run.report["diagnostics"], json!([record]), "{}", run.report);
    for leak in [
        "plugin-host.mjs",
        "node:internal",
        "file://",
        "(host)",
        "(none)",
    ] {
        assert!(
            !run.stderr.contains(leak),
            "leaked {leak:?}\n{}",
            run.stderr
        );
    }
}

#[test]
fn a_bug_in_setup_shows_the_plugin_frame_once() {
    expect_failure(
        "export default {\n  name: \"demo\",\n  setup() {\n    throw new Error(\"planner.json: name is missing\");\n  },\n};\n",
        &[],
        "✗ error: plugin `demo` failed in hook `setup`: Error: planner.json: name is missing
 --> plugin.mjs:4:11
  |
3 |   setup() {
4 |     throw new Error(\"planner.json: name is missing\");
  |           ^
5 |   },
  |
  = plugin stack:
    at Object.setup (plugin.mjs:4:11)",
        json!({
            "code": "ZB033",
            "severity": "error",
            "message": "plugin `demo` failed in hook `setup`: Error: planner.json: name is missing",
            "sourceId": "plugin:demo",
            "file": "plugin.mjs",
            "line": 4,
            "byteColumn": 11
        }),
    );
}

#[test]
fn a_user_error_in_pre_build_points_at_the_data_file_without_a_stack() {
    // The plugin's own copy of the class, as a bundled plugin has it: the
    // host recognises the brand, not the class.
    let plugin = format!(
        "{BRAND}class PluginUserError extends Error {{\n  constructor(message, options) {{ super(message); Object.assign(this, options); this[BRAND] = true; }}\n}}\nexport default {{\n  name: \"demo\",\n  preBuild() {{ throw new PluginUserError(\"name is missing\", {{ file: \"planner.json\", line: 3, byteColumn: 5 }}); }},\n}};\n"
    );
    expect_failure(
        &plugin,
        &[(
            "planner.json",
            "{\n  \"title\": \"x\",\n  \"名\": \"\"\n}\n",
        )],
        "✗ error: name is missing
 --> planner.json:3:4
  |
2 |   \"title\": \"x\",
3 |   \"名\": \"\"
  |    ^
4 | }
  |
  = reported by plugin `demo` in hook `preBuild`",
        json!({
            "code": "ZB033",
            "severity": "error",
            "message": "name is missing",
            "sourceId": "plugin:demo",
            "file": "planner.json",
            "line": 3,
            "byteColumn": 5
        }),
    );
}

#[test]
fn a_branded_error_in_post_build_without_a_location_prints_its_message_and_cause() {
    let plugin = format!(
        "{BRAND}export default {{\n  name: \"demo\",\n  postBuild() {{\n    const err = new Error(\"set SITE_URL first\", {{ cause: new TypeError(\"undefined is not a URL\") }});\n    err[BRAND] = true;\n    throw err;\n  }},\n}};\n"
    );
    expect_failure(
        &plugin,
        &[],
        "✗ error: set SITE_URL first
  = caused by: TypeError: undefined is not a URL
  = reported by plugin `demo` in hook `postBuild`",
        json!({
            "code": "ZB033",
            "severity": "error",
            "message": "set SITE_URL first",
            "sourceId": "plugin:demo"
        }),
    );
}

#[test]
fn a_bug_in_a_virtual_module_loader_names_the_module() {
    expect_failure(
        "export default {\n  name: \"demo\",\n  setup(ctx) {\n    ctx.addVirtualModule(\"virtual:data\", () => {\n      throw new TypeError(\"bad data\");\n    });\n  },\n};\n",
        &[(
            "pages/index.tsx",
            "import data from \"virtual:data\";\nexport default function P() { return <html><body>{String(data)}</body></html>; }\n",
        )],
        "✗ error: plugin `demo` failed in hook `virtual module \"virtual:data\"`: TypeError: bad data
 --> plugin.mjs:5:13
  |
4 |     ctx.addVirtualModule(\"virtual:data\", () => {
5 |       throw new TypeError(\"bad data\");
  |             ^
6 |     });
  |
  = plugin stack:
    at Object.loader (plugin.mjs:5:13)",
        json!({
            "code": "ZB033",
            "severity": "error",
            "message": "plugin `demo` failed in hook `virtual module \"virtual:data\"`: TypeError: bad data",
            "sourceId": "plugin:demo",
            "file": "plugin.mjs",
            "line": 5,
            "byteColumn": 13
        }),
    );
}

#[test]
fn a_plugin_with_a_syntax_error_is_reported_at_its_line() {
    expect_failure(
        "export default {\n  name: \"demo\",\n  setup() { const a = ; },\n};\n",
        &[],
        "✗ error: plugin `./plugin.mjs` could not be loaded: SyntaxError: Unexpected token ';'
 --> plugin.mjs:3:23
  |
2 |   name: \"demo\",
3 |   setup() { const a = ; },
  |                       ^
4 | };
  |",
        json!({
            "code": "ZB033",
            "severity": "error",
            "message": "plugin `./plugin.mjs` could not be loaded: SyntaxError: Unexpected token ';'",
            "sourceId": "plugin:./plugin.mjs",
            "file": "plugin.mjs",
            "line": 3,
            "byteColumn": 23
        }),
    );
}

#[test]
fn process_exit_in_a_hook_names_the_plugin_and_the_call() {
    expect_failure(
        "export default {\n  name: \"demo\",\n  preBuild() {\n    process.exit(3);\n  },\n};\n",
        &[],
        "✗ error: plugin `demo` failed in hook `preBuild`: the plugin called process.exit(3); throw an error to stop the build instead
 --> plugin.mjs:4:13
  |
3 |   preBuild() {
4 |     process.exit(3);
  |             ^
5 |   },
  |
  = plugin stack:
    at Object.preBuild (plugin.mjs:4:13)",
        json!({
            "code": "ZB033",
            "severity": "error",
            "message": "plugin `demo` failed in hook `preBuild`: the plugin called process.exit(3); throw an error to stop the build instead",
            "sourceId": "plugin:demo",
            "file": "plugin.mjs",
            "line": 4,
            "byteColumn": 13
        }),
    );
}

#[test]
fn a_late_throw_names_the_plugin_and_the_hook() {
    expect_failure(
        "export default {\n  name: \"demo\",\n  preBuild() {\n    setTimeout(() => {\n      throw new Error(\"late boom\");\n    }, 1);\n    return new Promise((resolve) => setTimeout(resolve, 2000));\n  },\n};\n",
        &[],
        "✗ error: plugin `demo` failed in hook `preBuild`: Error: late boom
 --> plugin.mjs:5:13
  |
4 |     setTimeout(() => {
5 |       throw new Error(\"late boom\");
  |             ^
6 |     }, 1);
  |
  = plugin stack:
    at Timeout._onTimeout (plugin.mjs:5:13)",
        json!({
            "code": "ZB033",
            "severity": "error",
            "message": "plugin `demo` failed in hook `preBuild`: Error: late boom",
            "sourceId": "plugin:demo",
            "file": "plugin.mjs",
            "line": 5,
            "byteColumn": 13
        }),
    );
}

fn expect_success(plugin: &str, line: &str, records: Value) {
    let dir = project(plugin, &[]);
    let Some(run) = build(dir.path()) else {
        return;
    };
    assert_eq!(run.code, 0, "exit code\n{}", run.stderr);
    assert_eq!(
        run.stderr.lines().filter(|l| *l == line).count(),
        1,
        "expected {line:?} once\n{}",
        run.stderr
    );
    assert_eq!(run.report["status"], "success", "{}", run.report);
    assert_eq!(run.report["diagnostics"], records, "{}", run.report);
}

#[test]
fn a_plugin_write_to_stdout_is_a_warning_and_the_build_goes_on() {
    expect_success(
        "export default { name: \"demo\", preBuild() { process.stdout.write(\".\"); } };\n",
        "zfb warn: ZB006 plugin-host:stdout: .",
        json!([{
            "code": "ZB006",
            "severity": "warning",
            "message": ".",
            "sourceId": "plugin-host:stdout"
        }]),
    );
}

#[test]
fn a_child_process_on_inherited_stdout_does_not_break_the_reply() {
    expect_success(
        "import { spawnSync } from \"node:child_process\";\nexport default { name: \"demo\", preBuild() { spawnSync(process.execPath, [\"-e\", \"process.stdout.write('child output')\"], { stdio: \"inherit\" }); } };\n",
        "zfb warn: ZB006 plugin-host:stdout: child output",
        json!([{
            "code": "ZB006",
            "severity": "warning",
            "message": "child output",
            "sourceId": "plugin-host:stdout"
        }]),
    );
}

#[test]
fn a_misspelled_hook_is_warned() {
    expect_success(
        "export default { name: \"demo\", prebuild() {} };\n",
        "zfb warn: ZB034 plugin:demo: `prebuild` is not a plugin hook and is never called; did you mean `preBuild`?",
        json!([{
            "code": "ZB034",
            "severity": "warning",
            "message": "`prebuild` is not a plugin hook and is never called; did you mean `preBuild`?",
            "sourceId": "plugin:demo"
        }]),
    );
}
