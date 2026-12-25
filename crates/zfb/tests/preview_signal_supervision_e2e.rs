//! Process-level adapter preview supervision (#3428).
//!
//! The harness owns each zfb process group and records the child group for
//! emergency cleanup in Drop if an assertion fails.
//! The stop under test targets the recorded zfb PID alone. The supervisor owns
//! the separate adapter child group (zfb starts the adapter bin with `node`,
//! faked here on PATH) and its listener grandchild. A launcher that discards
//! signals instead of waiting is outside this scenario.
#![cfg(unix)]

use std::fs::{self, File};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

const DEADLINE: Duration = Duration::from_secs(30);
const OVERALL_DEADLINE: Duration = Duration::from_secs(120);

thread_local! {
    static STARTED: Instant = Instant::now();
}

#[test]
fn preview_grandchild_helper() {
    if std::env::var_os("PREVIEW_GRANDCHILD").is_none() {
        return;
    }
    let port: u16 = std::env::var("PREVIEW_PORT").unwrap().parse().unwrap();
    let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
    // #5262: write then rename, so a reader never sees the file created but
    // still empty (the listener above is already accepting at that point).
    let pid_file = PathBuf::from(std::env::var("PREVIEW_PID_FILE").unwrap());
    let partial = pid_file.with_extension("pid.partial");
    fs::write(&partial, std::process::id().to_string()).unwrap();
    fs::rename(&partial, &pid_file).unwrap();
    loop {
        let _ = listener.accept();
    }
}

fn until(mut ready: impl FnMut() -> bool, description: &str) {
    let deadline = Instant::now() + DEADLINE;
    loop {
        if ready() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {description}"
        );
        STARTED.with(|started| {
            assert!(
                started.elapsed() < OVERALL_DEADLINE,
                "preview case exceeded overall watchdog"
            );
        });
        thread::sleep(Duration::from_millis(10));
    }
}

fn free_port() -> u16 {
    TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn connected(port: u16) -> bool {
    TcpStream::connect_timeout(
        &SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_millis(50),
    )
    .is_ok()
}

/// The pid in `path` once the file holds one.
fn read_pid(path: &std::path::Path) -> Option<i32> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn pid_alive(pid: i32) -> bool {
    // SAFETY: read-only probe of a pid written by our own helper process.
    unsafe { libc::kill(pid, 0) == 0 }
}

struct Preview {
    _fixture: TempDir,
    child: Child,
    port: u16,
    pid_file: PathBuf,
    launcher_pid_file: PathBuf,
    stderr: PathBuf,
}

impl Preview {
    fn start(mode: &str) -> Self {
        let fixture = tempfile::tempdir().unwrap();
        fs::create_dir(fixture.path().join("dist")).unwrap();
        fs::write(
            fixture.path().join("zfb.config.json"),
            r#"{"adapter":"@takazudo/zfb-adapter-cloudflare"}"#,
        )
        .unwrap();
        fs::write(fixture.path().join("cloudflare.config.ts"), "").unwrap();
        fs::create_dir_all(fixture.path().join(".cloudflare/output/v1")).unwrap();
        fs::write(
            fixture.path().join(".cloudflare/output/v1/config.json"),
            "{}",
        )
        .unwrap();
        let adapter = fixture
            .path()
            .join("node_modules/@takazudo/zfb-adapter-cloudflare");
        fs::create_dir_all(adapter.join("bin")).unwrap();
        fs::write(
            adapter.join("package.json"),
            r#"{"bin":{"zfb-adapter-cloudflare":"./bin/cli.mjs"}}"#,
        )
        .unwrap();
        fs::write(adapter.join("bin/cli.mjs"), "").unwrap();
        let bin_dir = fixture.path().join("bin");
        fs::create_dir(&bin_dir).unwrap();
        let node = bin_dir.join("node");
        fs::write(
            &node,
            r#"#!/bin/sh
case "$1" in */zfb-adapter-cloudflare/bin/cli.mjs) script=yes ;; *) script=no ;; esac
if [ "$script" = yes ] && [ "$2" = preview ]; then
  echo $$ > "$PREVIEW_LAUNCHER_PID_FILE.partial"
  mv "$PREVIEW_LAUNCHER_PID_FILE.partial" "$PREVIEW_LAUNCHER_PID_FILE"
  case "$PREVIEW_MODE" in
    exit0) exit 0 ;;
    exit7) exit 7 ;;
  esac
  "$PREVIEW_HELPER_EXE" --exact preview_grandchild_helper --nocapture &
  wait $!
  exit $?
fi
exit 86
"#,
        )
        .unwrap();
        fs::set_permissions(&node, fs::Permissions::from_mode(0o755)).unwrap();
        let port = free_port();
        let pid_file = fixture.path().join("grandchild.pid");
        let launcher_pid_file = fixture.path().join("launcher.pid");
        let stderr = fixture.path().join("stderr.log");
        let stdout = fixture.path().join("stdout.log");
        let path = format!("{}:{}", bin_dir.display(), std::env::var("PATH").unwrap());
        let child = Command::new(env!("CARGO_BIN_EXE_zfb"))
            .args(["preview", "--port", &port.to_string()])
            .current_dir(fixture.path())
            .env("PATH", path)
            .env("PREVIEW_MODE", mode)
            .env("PREVIEW_HELPER_EXE", std::env::current_exe().unwrap())
            .env("PREVIEW_GRANDCHILD", "1")
            .env("PREVIEW_PORT", port.to_string())
            .env("PREVIEW_PID_FILE", &pid_file)
            .env("PREVIEW_LAUNCHER_PID_FILE", &launcher_pid_file)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::from(File::create(stdout).unwrap()))
            .stderr(Stdio::from(File::create(&stderr).unwrap()))
            .spawn()
            .unwrap();
        Self {
            _fixture: fixture,
            child,
            port,
            pid_file,
            launcher_pid_file,
            stderr,
        }
    }

    fn listening() -> Self {
        for attempt in 0..=1 {
            let mut preview = Self::start("listen");
            let deadline = Instant::now() + DEADLINE;
            loop {
                if read_pid(&preview.pid_file).is_some() && connected(preview.port) {
                    return preview;
                }
                if preview.child.try_wait().unwrap().is_some() {
                    let stderr = fs::read_to_string(&preview.stderr).unwrap();
                    if attempt == 0 && stderr.contains("Address already in use") {
                        break;
                    }
                    panic!("zfb exited before listener ready: {stderr}");
                }
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for grandchild listener"
                );
                STARTED.with(|started| assert!(started.elapsed() < OVERALL_DEADLINE));
                thread::sleep(Duration::from_millis(10));
            }
        }
        unreachable!("the second port attempt returns or panics")
    }

    fn ready(&mut self) -> i32 {
        until(
            || {
                assert!(
                    self.child.try_wait().unwrap().is_none(),
                    "zfb exited before listener ready: {}",
                    fs::read_to_string(&self.stderr).unwrap()
                );
                read_pid(&self.pid_file).is_some() && connected(self.port)
            },
            "grandchild listener",
        );
        read_pid(&self.pid_file).expect("the wait above saw a pid")
    }

    fn signal(&self, signal: i32) {
        // SAFETY: target is the direct zfb child PID, never its process group.
        assert_eq!(unsafe { libc::kill(self.child.id() as i32, signal) }, 0);
    }

    fn exit(&mut self) -> ExitStatus {
        let mut status = None;
        until(
            || {
                status = self.child.try_wait().unwrap();
                status.is_some()
            },
            "zfb exit",
        );
        status.unwrap()
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        if let Some(pid) = read_pid(&self.launcher_pid_file) {
            // SAFETY: the supervisor created this separate adapter process group.
            if pid > 1 && pid != unsafe { libc::getpgrp() } {
                unsafe { libc::kill(-pid, libc::SIGKILL) };
            }
        }
        // SAFETY: this group was made exclusively for the zfb process we spawned.
        unsafe { libc::kill(-(self.child.id() as i32), libc::SIGKILL) };
        let _ = self.child.wait();
    }
}

fn assert_stopped(preview: &mut Preview, signal: i32) {
    let pid = preview.ready();
    preview.signal(signal);
    assert_eq!(
        preview.exit().code(),
        Some(128 + signal),
        "{}",
        fs::read_to_string(&preview.stderr).unwrap()
    );
    until(|| !pid_alive(pid), "grandchild exit");
    until(
        || TcpListener::bind(("127.0.0.1", preview.port)).is_ok(),
        "port release",
    );
    assert!(!fs::read_to_string(&preview.stderr).unwrap().contains("✗"));
}

#[test]
fn signal_stops_tree_and_frees_port() {
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        let mut preview = Preview::listening();
        assert_stopped(&mut preview, signal);
    }
}

#[test]
fn child_exit_status_is_preserved() {
    let mut ok = Preview::start("exit0");
    assert_eq!(ok.exit().code(), Some(0));
    let mut failed = Preview::start("exit7");
    assert_eq!(failed.exit().code(), Some(1));
    let stderr = fs::read_to_string(&failed.stderr).unwrap();
    assert!(
        stderr.contains("zfb-adapter-cloudflare preview exited with status 7"),
        "{stderr}"
    );
}

#[test]
fn concurrent_previews_are_isolated() {
    let mut first = Preview::listening();
    let mut second = Preview::listening();
    let _first_pid = first.ready();
    let second_pid = second.ready();
    assert_stopped(&mut first, libc::SIGTERM);
    assert!(pid_alive(second_pid));
    assert!(connected(second.port));
    assert_stopped(&mut second, libc::SIGTERM);
}
