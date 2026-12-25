//! Process tests for `zfb new` (#5343): which package manager installs the
//! dependencies, `--no-install`, the printed next steps, and that generated
//! files stay out of `git status` in every template.
//!
//! Fake `npm`/`pnpm`/`yarn`/`bun` programs on an isolated PATH record how they
//! were called, so no network or real install runs. `zfb new` never boots V8.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use zfb_test_utils::zfb_binary;

const TEMPLATES: [&str; 3] = ["basic-blog", "cloudflare", "node-free"];

struct Sandbox {
    _tmp: tempfile::TempDir,
    work: PathBuf,
    bin: PathBuf,
    log: PathBuf,
}

impl Sandbox {
    fn new(fakes: &[&str]) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        let bin = tmp.path().join("bin");
        let log = tmp.path().join("calls.log");
        fs::create_dir_all(&work).unwrap();
        fs::create_dir_all(&bin).unwrap();
        for name in fakes {
            write_fake(&bin, name);
        }
        Self {
            _tmp: tmp,
            work,
            bin,
            log,
        }
    }

    fn zfb_new(&self, args: &[&str], user_agent: Option<&str>, exit: i32) -> Output {
        let mut cmd = Command::new(zfb_binary!());
        cmd.arg("new")
            .args(args)
            .current_dir(&self.work)
            .env("PATH", &self.bin)
            .env("FAKE_LOG", &self.log)
            .env("FAKE_EXIT", exit.to_string())
            .env("NO_COLOR", "1")
            .env_remove("npm_config_user_agent");
        if let Some(agent) = user_agent {
            cmd.env("npm_config_user_agent", agent);
        }
        cmd.output().unwrap()
    }

    /// One line per fake call: `<program> <args> @ <folder name>`.
    fn calls(&self) -> Vec<String> {
        fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(|line| line.trim().to_string())
            .collect()
    }
}

#[cfg(unix)]
fn write_fake(bin: &Path, name: &str) {
    use std::os::unix::fs::PermissionsExt;
    let path = bin.join(name);
    fs::write(
        &path,
        format!(
            "#!/bin/sh\necho \"{name} $* @ ${{PWD##*/}}\" >> \"$FAKE_LOG\"\nexit \"$FAKE_EXIT\"\n"
        ),
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(windows)]
fn write_fake(bin: &Path, name: &str) {
    fs::write(
        bin.join(format!("{name}.cmd")),
        format!(
            "@echo off\r\nfor %%I in (.) do echo {name} %* @ %%~nxI>> \"%FAKE_LOG%\"\r\nexit /b %FAKE_EXIT%\r\n"
        ),
    )
    .unwrap();
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn assert_ok(output: &Output) -> String {
    let all = text(output);
    assert!(output.status.success(), "zfb new failed: {all}");
    all
}

#[test]
fn direct_run_installs_with_pnpm_first() {
    let sb = Sandbox::new(&["pnpm", "npm"]);
    let out = assert_ok(&sb.zfb_new(&["site"], None, 0));
    assert_eq!(sb.calls(), ["pnpm install @ site"]);
    assert!(
        out.contains("installing dependencies with pnpm (skip with --no-install)"),
        "{out}"
    );
    assert!(out.contains("Next: cd site && pnpm dev"), "{out}");
}

#[test]
fn direct_run_falls_back_to_npm_without_pnpm() {
    let sb = Sandbox::new(&["npm"]);
    let out = assert_ok(&sb.zfb_new(&["site"], None, 0));
    assert_eq!(sb.calls(), ["npm install @ site"]);
    assert!(out.contains("Next: cd site && npm run dev"), "{out}");
}

#[test]
fn direct_run_without_any_package_manager_prints_the_install_command() {
    let sb = Sandbox::new(&[]);
    let out = assert_ok(&sb.zfb_new(&["site"], None, 0));
    assert!(
        out.contains("neither pnpm nor npm was found on PATH"),
        "{out}"
    );
    assert!(
        out.contains("Next: cd site && npm install && npm run dev"),
        "{out}"
    );
    assert!(sb.work.join("site/package.json").is_file());
}

#[test]
fn the_launching_package_manager_installs() {
    for (agent, program, next) in [
        ("npm/11.6.0 node/v24.11.0 linux x64", "npm", "npm run dev"),
        (
            "pnpm/12.26.0 npm/? node/v24.11.0 linux x64",
            "pnpm",
            "pnpm dev",
        ),
        (
            "yarn/1.22.22 npm/? node/v24.11.0 linux x64",
            "yarn",
            "yarn dev",
        ),
        (
            "yarn/4.12.0 npm/? node/v24.11.0 linux x64",
            "yarn",
            "yarn dev",
        ),
        (
            "bun/1.3.5 npm/? node/v24.3.0 linux x64",
            "bun",
            "bun run dev",
        ),
    ] {
        let sb = Sandbox::new(&["pnpm", "npm", "yarn", "bun"]);
        let out = assert_ok(&sb.zfb_new(&["site"], Some(agent), 0));
        assert_eq!(sb.calls(), [format!("{program} install @ site")], "{agent}");
        assert!(
            out.contains(&format!("Next: cd site && {next}")),
            "{agent}: {out}"
        );
    }
}

#[test]
fn yarn_berry_gets_a_node_modules_linker_and_yarn_classic_does_not() {
    let sb = Sandbox::new(&["yarn"]);
    assert_ok(&sb.zfb_new(&["berry"], Some("yarn/4.12.0 npm/? node/v24.11.0"), 0));
    let site = sb.work.join("berry");
    assert_eq!(
        fs::read_to_string(site.join(".yarnrc.yml")).unwrap(),
        "nodeLinker: node-modules\n"
    );
    assert_eq!(fs::read_to_string(site.join("yarn.lock")).unwrap(), "");

    assert_ok(&sb.zfb_new(&["classic"], Some("yarn/1.22.22 npm/? node/v24.11.0"), 0));
    assert!(!sb.work.join("classic/.yarnrc.yml").exists());

    assert_ok(&sb.zfb_new(
        &["nf", "--template", "node-free"],
        Some("yarn/4.12.0 npm/? node/v24.11.0"),
        0,
    ));
    assert!(!sb.work.join("nf/.yarnrc.yml").exists());
}

#[test]
fn no_install_skips_the_install_and_prints_its_command() {
    let sb = Sandbox::new(&["pnpm", "npm"]);
    let out = assert_ok(&sb.zfb_new(&["site", "--no-install"], None, 0));
    assert!(sb.calls().is_empty(), "{:?}", sb.calls());
    assert!(
        out.contains("Next: cd site && pnpm install && pnpm dev"),
        "{out}"
    );

    let out = assert_ok(&sb.zfb_new(
        &["site2", "--no-install"],
        Some("bun/1.3.5 npm/? node/v24.3.0"),
        0,
    ));
    assert!(sb.calls().is_empty(), "{:?}", sb.calls());
    assert!(
        out.contains("Next: cd site2 && bun install && bun run dev"),
        "{out}"
    );
}

#[test]
fn a_failed_install_keeps_the_scaffold_and_does_not_try_another_tool() {
    let sb = Sandbox::new(&["pnpm", "npm"]);
    let out = assert_ok(&sb.zfb_new(&["site"], Some("npm/11.6.0 node/v24.11.0"), 1));
    assert_eq!(sb.calls(), ["npm install @ site"]);
    assert!(out.contains("npm install failed"), "{out}");
    assert!(
        out.contains("Next: cd site && npm install && npm run dev"),
        "{out}"
    );
    assert!(sb.work.join("site/package.json").is_file());
}

/// #5296: a `pnpm` script without a `#!` line failed with "Exec format
/// error"; a shell runs such a script with `sh`, and so does zfb new now.
#[cfg(unix)]
#[test]
fn a_package_manager_script_without_a_shebang_still_runs() {
    use std::os::unix::fs::PermissionsExt;
    let sb = Sandbox::new(&[]);
    let pnpm = sb.bin.join("pnpm");
    fs::write(
        &pnpm,
        "echo \"pnpm $* @ ${PWD##*/}\" >> \"$FAKE_LOG\"\nexit \"$FAKE_EXIT\"\n",
    )
    .unwrap();
    fs::set_permissions(&pnpm, fs::Permissions::from_mode(0o755)).unwrap();
    let out = assert_ok(&sb.zfb_new(&["site"], None, 0));
    assert_eq!(sb.calls(), ["pnpm install @ site"], "{out}");
    assert!(out.contains("Next: cd site && pnpm dev"), "{out}");
}

/// #5303: a source build reports 0.0.0, and an exact `=0.0.0` pin never
/// installs. Its projects depend on `latest` and say so; a release pins itself.
#[test]
fn the_zfb_packages_are_pinned_to_an_installable_version() {
    let version = Command::new(zfb_binary!()).arg("-V").output().unwrap();
    let version = String::from_utf8_lossy(&version.stdout);
    let version = version.trim().trim_start_matches("zfb ").to_string();
    let sb = Sandbox::new(&[]);
    let out = assert_ok(&sb.zfb_new(&["site", "--no-install"], None, 0));
    let pkg: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(sb.work.join("site/package.json")).unwrap())
            .unwrap();
    let expected = if version == "0.0.0" {
        assert!(out.contains("built from source (version 0.0.0)"), "{out}");
        "latest".to_string()
    } else {
        assert!(!out.contains("built from source"), "{out}");
        format!("={version}")
    };
    for name in ["@takazudo/zfb", "@takazudo/zfb-runtime"] {
        assert_eq!(
            pkg["dependencies"][name],
            expected.as_str(),
            "{name}: {pkg}"
        );
    }
}

#[test]
fn help_mentions_no_install() {
    let out = Command::new(zfb_binary!())
        .args(["new", "--help"])
        .output()
        .unwrap();
    let all = assert_ok(&out);
    assert!(all.contains("--no-install"), "{all}");
}

/// Files zfb writes while it runs (`.zfb/graph.bin` from `zfb dev`, the
/// `.zfb-build/` staging, `dist/`, an install's `node_modules/`) must not show
/// up in `git status` of a new project, in any template.
#[test]
fn generated_files_stay_out_of_git_status_in_every_template() {
    let Some(git) = zfb_build::find_program_on_path("git") else {
        zfb_test_utils::skip_or_fail("git", "git is not on PATH");
        return;
    };
    let sb = Sandbox::new(&[]);
    for template in TEMPLATES {
        let out =
            assert_ok(&sb.zfb_new(&[template, "--template", template, "--no-install"], None, 0));
        assert!(out.contains("Created"), "{template}: {out}");
        let site = sb.work.join(template);
        let run_git = |args: &[&str]| {
            let out = Command::new(&git)
                .args(args)
                .current_dir(&site)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("HOME", &sb.work)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{template}: git {args:?}: {}",
                text(&out)
            );
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        run_git(&["init", "-q"]);
        let fresh = run_git(&["status", "--porcelain", "--untracked-files=all"]);
        assert!(!fresh.is_empty(), "{template}: the scaffold has files");

        for generated in [
            ".zfb/graph.bin",
            ".zfb-build/dev-pages/index.html",
            "dist/index.html",
            "node_modules/pkg/index.js",
            ".zfb-virtual-1.mjs",
            "pages/.zfb-plugin-bundle-1.mjs",
        ] {
            let path = site.join(generated);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "generated").unwrap();
        }
        let after = run_git(&["status", "--porcelain", "--untracked-files=all"]);
        assert_eq!(
            fresh, after,
            "{template}: generated files showed up in git status"
        );
    }
}

/// An existing folder: empty is fine, anything in it is kept and refused, and
/// a file of the same name is refused.
#[test]
fn an_existing_destination_is_used_only_when_empty() {
    let sb = Sandbox::new(&[]);
    fs::create_dir_all(sb.work.join("empty")).unwrap();
    assert_ok(&sb.zfb_new(&["empty", "--no-install"], None, 0));
    assert!(sb.work.join("empty/package.json").is_file());

    fs::create_dir_all(sb.work.join("busy")).unwrap();
    fs::write(sb.work.join("busy/notes.txt"), "mine").unwrap();
    let out = sb.zfb_new(&["busy", "--no-install"], None, 0);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        text(&out).contains("already exists and is not empty"),
        "{}",
        text(&out)
    );
    assert_eq!(
        fs::read_to_string(sb.work.join("busy/notes.txt")).unwrap(),
        "mine"
    );
    assert!(!sb.work.join("busy/package.json").exists());

    fs::write(sb.work.join("file"), "x").unwrap();
    let out = sb.zfb_new(&["file", "--no-install"], None, 0);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(text(&out).contains("is not a directory"), "{}", text(&out));
}
