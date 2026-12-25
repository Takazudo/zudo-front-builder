//! Process tests for the CLI's usage contract (#5344): exit code 2 for a
//! usage error, help on the right stream, a port that is already taken for
//! `zfb preview`, and `zfb wind audit` in a folder with nothing to read.
//!
//! None of these boot V8 or bundle anything.

use std::fs;
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use zfb_test_utils::zfb_binary;

fn zfb(args: &[&str], cwd: &Path) -> Output {
    Command::new(zfb_binary!())
        .args(args)
        .current_dir(cwd)
        .env("NO_COLOR", "1")
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn no_arguments_prints_usage_on_stderr_and_exits_2() {
    let dir = tempfile::tempdir().unwrap();
    let out = zfb(&[], dir.path());
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(out.stdout.is_empty(), "{}", text(&out.stdout));
    assert!(
        text(&out.stderr).contains("Usage: zfb [OPTIONS] <COMMAND>"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn an_unknown_command_or_flag_exits_2() {
    let dir = tempfile::tempdir().unwrap();
    for (args, says) in [
        (&["bogus"][..], "unrecognized subcommand 'bogus'"),
        (&["build", "--bogus"][..], "unexpected argument '--bogus'"),
        (&["new"][..], "<NAME>"),
    ] {
        let out = zfb(args, dir.path());
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
        assert!(
            text(&out.stderr).contains(says),
            "{args:?}: {}",
            text(&out.stderr)
        );
        assert!(!dir.path().join("bogus").exists());
    }
}

#[test]
fn help_goes_to_stdout_and_exits_0() {
    let dir = tempfile::tempdir().unwrap();
    for (args, says) in [
        (&["--help"][..], "Usage: zfb [OPTIONS] <COMMAND>"),
        (&["build", "--help"][..], "Usage: zfb build [OPTIONS]"),
        (&["help", "preview"][..], "Usage: zfb preview [OPTIONS]"),
    ] {
        let out = zfb(args, dir.path());
        assert_eq!(out.status.code(), Some(0), "{args:?}: {out:?}");
        assert!(
            text(&out.stdout).contains(says),
            "{args:?}: {}",
            text(&out.stdout)
        );
    }
}

/// The message and the fix come from `commands/server_bind.rs` (cli-3).
#[test]
fn preview_on_a_port_in_use_names_the_port_and_the_fix() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("dist")).unwrap();
    fs::write(dir.path().join("dist/index.html"), "<p>hi</p>").unwrap();
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port().to_string();

    let mut child = Command::new(zfb_binary!())
        .args(["preview", "--port", &port, "--host", "127.0.0.1"])
        .current_dir(dir.path())
        .env("NO_COLOR", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("zfb preview kept running on a port that was already taken");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let out = child.wait_with_output().unwrap();
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains(&format!("port {port} is already in use")),
        "{stderr}"
    );
    assert!(stderr.contains("--port"), "{stderr}");
    drop(taken);
}

/// 10.1.0 printed `outcome: complete` and exited 0 after reading no file.
#[test]
fn wind_audit_with_nothing_to_read_fails() {
    let dir = tempfile::tempdir().unwrap();
    let out = zfb(&["wind", "audit"], dir.path());
    let stdout = text(&out.stdout);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stdout}{stderr}");
    assert!(
        stderr.contains("wind audit scanned no source files"),
        "{stderr}"
    );
    assert!(stderr.contains("--project-root"), "{stderr}");
    assert!(!stdout.contains("outcome: complete"), "{stdout}");

    let out = zfb(&["wind", "audit", "--json"], dir.path());
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(out.stdout.is_empty(), "{}", text(&out.stdout));

    fs::create_dir_all(dir.path().join("pages")).unwrap();
    fs::write(
        dir.path().join("pages/index.tsx"),
        "export default () => <p class=\"flex\">hi</p>;\n",
    )
    .unwrap();
    let out = zfb(&["wind", "audit"], dir.path());
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(
        text(&out.stdout).contains("outcome: complete"),
        "{}",
        text(&out.stdout)
    );
}
