//! R24 (#5217): an interrupted Cloudflare build must not block later builds.
//!
//! zfb 10.1.0 made the Cloudflare build/package lock a bare directory that
//! only `Drop` removed, so Ctrl+C or SIGKILL left it behind and every later
//! build failed with `File exists (os error 17)`, plus a left-over
//! `.zfb-cloudflare-stage-*` directory. These real `zfb build` runs over a
//! minimal Cloudflare-adapter project interrupt a build once its lock and
//! staging directory exist, then require the next build to pass and leave no
//! staging directory; and they freeze one build (SIGSTOP) while a second one
//! starts, which must stop with the lock path, the owner and how to remove it.
//! It also holds the Cloudflare half of R1 (#5275): an unrecorded `--outdir`
//! is never replaced.
//!
//! Unix only: it drives real signals. The lock rule itself is unit-tested on
//! every platform in `commands::cloudflare_lock`. Serialized by nextest's
//! `e2e-heavy-unlocked` group.
#![cfg(unix)]

use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

#[path = "support/e2e_platform.rs"]
mod e2e_platform;

use e2e_platform::link_dir;
use zfb_test_utils::zfb_binary;

const LOCK: &str = ".cloudflare/output/.zfb-packaging";
const STAGE_DEADLINE: Duration = Duration::from_secs(60);
const EXIT_DEADLINE: Duration = Duration::from_secs(60);

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

fn node_available() -> bool {
    let node = Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !node {
        // CI must never report a skipped acceptance run as a pass.
        assert!(
            std::env::var_os("CI").is_none(),
            "[cloudflare_lock_e2e] node is required in CI"
        );
        eprintln!("[cloudflare_lock_e2e] node unavailable; skipping.");
    }
    node
}

struct Project {
    _temp: tempfile::TempDir,
    _node_modules: tempfile::TempDir,
    root: PathBuf,
}

impl Project {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        // zfb reports paths under its getcwd(), which resolves symlinks such as
        // macOS /var -> /private/var, so expect the resolved temp root.
        let root = fs::canonicalize(temp.path()).unwrap().join("project");
        fs::create_dir_all(root.join("pages")).unwrap();
        fs::write(
            root.join("package.json"),
            r#"{ "name": "cloudflare-lock-fixture", "private": true, "type": "module" }"#,
        )
        .unwrap();
        fs::write(
            root.join("zfb.config.json"),
            r#"{ "wind": false, "adapter": "@takazudo/zfb-adapter-cloudflare" }"#,
        )
        .unwrap();
        // The staged Cloudflare build (and its lock) runs only with this file.
        fs::write(root.join("cloudflare.config.ts"), "").unwrap();
        fs::write(
            root.join("pages/index.tsx"),
            "export default function Home() {\n  return <html><body><main>LOCK_HOME</main></body></html>;\n}\n",
        )
        .unwrap();
        let (nm_handle, node_modules) =
            zfb::render_pipeline::embedded_node_modules().expect("extract embedded node_modules");
        let scope = node_modules.join("@takazudo");
        fs::create_dir_all(&scope).unwrap();
        link_dir(
            &workspace_root().join("packages/zfb-adapter-cloudflare"),
            &scope.join("zfb-adapter-cloudflare"),
        )
        .unwrap();
        let bin_dir = node_modules.join(".bin");
        fs::create_dir_all(&bin_dir).unwrap();
        std::os::unix::fs::symlink(
            "../@takazudo/zfb-adapter-cloudflare/bin/cli.mjs",
            bin_dir.join("zfb-adapter-cloudflare"),
        )
        .unwrap();
        link_dir(&node_modules, &root.join("node_modules")).unwrap();
        Self {
            _temp: temp,
            _node_modules: nm_handle,
            root,
        }
    }

    fn spawn_build(&self) -> Child {
        Command::new(zfb_binary!())
            .arg("build")
            .current_dir(&self.root)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .expect("spawn zfb build")
    }

    fn build(&self) -> (bool, String) {
        self.build_with(&[])
    }

    fn build_with(&self, args: &[&str]) -> (bool, String) {
        let output = Command::new(zfb_binary!())
            .arg("build")
            .args(args)
            .current_dir(&self.root)
            .output()
            .expect("run zfb build");
        (
            output.status.success(),
            format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
        )
    }

    fn stages(&self) -> Vec<String> {
        let names = |dir: &Path, prefix: &str| -> Vec<String> {
            fs::read_dir(dir)
                .map(|entries| {
                    entries
                        .filter_map(Result::ok)
                        .map(|e| e.file_name().to_string_lossy().into_owned())
                        .filter(|name| name.starts_with(prefix))
                        .collect()
                })
                .unwrap_or_default()
        };
        let mut found = names(&self.root, ".zfb-cloudflare-stage-");
        found.extend(names(&self.root.join(".cloudflare/output"), ".zfb-stage-"));
        found
    }

    fn recorded_stage(&self) -> Option<PathBuf> {
        fs::read_dir(&self.root)
            .ok()?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with(".zfb-cloudflare-stage-"))
                    && p.join("owner.json").is_file()
            })
    }

    /// Wait until the running build holds the lock and its staging dir has
    /// recorded its owner. A stage killed before that record is left alone by
    /// design (it may be another project's run that is starting).
    fn wait_for_stage(&self, build: &mut Child) {
        let start = Instant::now();
        while !(self.root.join(LOCK).is_dir() && self.recorded_stage().is_some()) {
            if let Some(status) = build.try_wait().unwrap() {
                panic!("the build finished ({status}) before it could be interrupted");
            }
            assert!(
                start.elapsed() < STAGE_DEADLINE,
                "the build never held the lock and a staging directory"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

fn signal_group(build: &Child, signal: libc::c_int) {
    // SAFETY: plain signal delivery to the process group we spawned.
    unsafe {
        libc::kill(-(build.id() as libc::pid_t), signal);
    }
}

fn wait_exit(build: &mut Child) -> std::process::ExitStatus {
    let start = Instant::now();
    loop {
        if let Some(status) = build.try_wait().unwrap() {
            return status;
        }
        assert!(start.elapsed() < EXIT_DEADLINE, "the build did not exit");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_build_interrupted_by_sigint_or_sigkill_does_not_block_the_next_one() {
    if !node_available() {
        return;
    }
    for (name, signal) in [("SIGINT", libc::SIGINT), ("SIGKILL", libc::SIGKILL)] {
        let project = Project::new();
        let mut build = project.spawn_build();
        project.wait_for_stage(&mut build);
        signal_group(&build, signal);
        let status = wait_exit(&mut build);
        assert!(!status.success(), "{name}: the interrupted build exited 0");

        let (ok, log) = project.build();
        assert!(
            ok,
            "{name}: the build after the interruption failed:\n{log}"
        );
        assert!(
            fs::read_to_string(project.root.join("dist/index.html"))
                .is_ok_and(|html| html.contains("LOCK_HOME")),
            "{name}: no fresh output:\n{log}"
        );
        assert_eq!(
            project.stages(),
            Vec::<String>::new(),
            "{name}: staging directories left behind"
        );
        assert!(
            !project.root.join(LOCK).exists(),
            "{name}: the lock was left behind"
        );
    }
}

#[test]
fn a_second_build_while_one_runs_stops_with_the_lock_path_and_owner() {
    if !node_available() {
        return;
    }
    let project = Project::new();
    let mut first = project.spawn_build();
    project.wait_for_stage(&mut first);
    signal_group(&first, libc::SIGSTOP);

    let (ok, log) = project.build();
    signal_group(&first, libc::SIGCONT);
    let lock = project.root.join(LOCK);
    assert!(
        !ok,
        "the second build must not run while the first holds the lock"
    );
    assert!(
        log.contains(&format!(
            "Cloudflare output is locked by zfb build (process {}) at {}. Wait for it to finish. If no zfb build or package is running, remove {}.",
            first.id(),
            lock.display(),
            lock.display()
        )),
        "{log}"
    );

    let status = wait_exit(&mut first);
    assert!(
        status.success(),
        "the first build must still finish: {status}"
    );
    assert!(!lock.exists(), "the first build must release the lock");
    assert_eq!(project.stages(), Vec::<String>::new());
}

#[test]
fn the_previous_output_left_only_in_a_killed_stage_survives_a_failing_next_build() {
    if !node_available() {
        return;
    }
    let project = Project::new();
    let (ok, log) = project.build();
    assert!(ok, "{log}");
    // Kill a second build once it has its stage, then put the published
    // output where a kill between publish's two renames leaves it: only in
    // that stage's `previous`, with no `dist`.
    let mut build = project.spawn_build();
    project.wait_for_stage(&mut build);
    let stage = project.recorded_stage().expect("the running build's stage");
    signal_group(&build, libc::SIGKILL);
    wait_exit(&mut build);
    fs::rename(project.root.join("dist"), stage.join("previous")).unwrap();

    // The next build fails after its cleanup ran.
    fs::write(
        project.root.join("pages/index.tsx"),
        "export default function Home( {\n",
    )
    .unwrap();
    let (ok, log) = project.build();
    assert!(!ok, "the broken page must fail the build:\n{log}");
    assert!(log.contains("restored the previous output to"), "{log}");
    assert!(
        fs::read_to_string(project.root.join("dist/index.html"))
            .is_ok_and(|html| html.contains("LOCK_HOME")),
        "the previous output must be back in dist:\n{log}"
    );
    assert_eq!(project.stages(), Vec::<String>::new());
    assert!(!project.root.join(LOCK).exists());
}

/// R1 (#5275): zfb 10.1.0 moved an authored `--outdir` folder aside and
/// deleted it when it published a Cloudflare build, exit 0. The staged build
/// follows the same rule as a plain one: an unrecorded folder with files
/// stops the build untouched, `--empty-outdir` allows it once, and the record
/// then lets later builds replace it without the flag.
#[test]
fn a_cloudflare_build_never_replaces_an_unrecorded_outdir() {
    if !node_available() {
        return;
    }
    let project = Project::new();
    let authored = project.root.join("authored");
    fs::create_dir_all(&authored).unwrap();
    fs::write(authored.join("notes.txt"), "mine").unwrap();

    let (ok, output) = project.build_with(&["--outdir", "authored"]);
    assert!(!ok, "the build must stop:\n{output}");
    assert!(
        output.contains("`authored`") && output.contains("--empty-outdir"),
        "the error must name the folder and the flag:\n{output}"
    );
    assert_eq!(
        fs::read_to_string(authored.join("notes.txt")).unwrap(),
        "mine",
        "the authored file must survive:\n{output}"
    );
    assert!(
        project.stages().is_empty(),
        "no staging directory may be left"
    );

    let (ok, output) = project.build_with(&["--outdir", "authored", "--empty-outdir"]);
    assert!(ok, "`--empty-outdir` must allow the build:\n{output}");
    assert!(!authored.join("notes.txt").exists(), "{output}");

    let (ok, output) = project.build_with(&["--outdir", "authored"]);
    assert!(ok, "the recorded folder must be accepted:\n{output}");
}
