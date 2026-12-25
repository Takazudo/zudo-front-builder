//! What a user sees from real `zfb dev` and `zfb preview` processes (cli-3,
//! #5341).
//!
//! zfb 10.1.0 printed nine internal startup lines before "ready", nothing
//! after a successful rebuild, a bare "Address already in use" for a busy
//! port, kept running (creating `dist/`, `.zfb/` and `.zfb-build/`) in a
//! folder with no project, and answered a missing page with an internal
//! "page not in cache" view instead of the project's `pages/404.tsx`.
//!
//! Takes the cross-binary flock, so the binary is in nextest's
//! `e2e-heavy-locked` group.
#![cfg(unix)]

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use zfb_test_utils::{zfb_binary, CrossBinaryE2eLock};

const BOOT_DEADLINE: Duration = Duration::from_secs(120);
const EXIT_DEADLINE: Duration = Duration::from_secs(60);
const REBUILD_DEADLINE: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(100);

const INDEX: &str =
    "export default function Home() { return <html><body><h1>home v1</h1></body></html>; }\n";
const NOT_FOUND: &str = "export default function NotFound() { return <html><body><h1>PROJECT_404_MARKER</h1></body></html>; }\n";

fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("pages")).unwrap();
    fs::write(root.join("zfb.config.json"), "{}").unwrap();
    fs::write(root.join("pages/index.tsx"), INDEX).unwrap();
    fs::write(root.join("pages/404.tsx"), NOT_FOUND).unwrap();
    dir
}

struct Server {
    child: Child,
    stdout: PathBuf,
    stderr: PathBuf,
    _logs: tempfile::TempDir,
}

impl Server {
    fn spawn(command: &mut Command) -> Self {
        let logs = tempfile::tempdir().unwrap();
        let stdout = logs.path().join("stdout.log");
        let stderr = logs.path().join("stderr.log");
        let child = command
            .env("NO_COLOR", "1")
            .env_remove("CLICOLOR_FORCE")
            .env_remove("FORCE_COLOR")
            .stdin(Stdio::null())
            .stdout(fs::File::create(&stdout).unwrap())
            .stderr(fs::File::create(&stderr).unwrap())
            .spawn()
            .expect("spawn zfb");
        Self {
            child,
            stdout,
            stderr,
            _logs: logs,
        }
    }

    fn stdout(&self) -> String {
        fs::read_to_string(&self.stdout).unwrap_or_default()
    }

    fn stderr(&self) -> String {
        fs::read_to_string(&self.stderr).unwrap_or_default()
    }

    fn logs(&self) -> String {
        format!(
            "--- stdout ---\n{}\n--- stderr ---\n{}",
            self.stdout(),
            self.stderr()
        )
    }

    fn v8_off(&self) -> bool {
        self.stderr().contains("direct-v8 = off")
    }

    /// Wait until stdout holds a line matching `want`, or the process exits.
    fn wait_for_line(&mut self, deadline: Duration, want: impl Fn(&str) -> bool) -> Option<String> {
        let start = Instant::now();
        while start.elapsed() < deadline {
            if let Some(line) = self.stdout().lines().find(|line| want(line)) {
                return Some(line.to_string());
            }
            if self.child.try_wait().unwrap().is_some() {
                return self
                    .stdout()
                    .lines()
                    .find(|line| want(line))
                    .map(String::from);
            }
            std::thread::sleep(POLL);
        }
        None
    }

    fn wait_for_exit(&mut self, deadline: Duration) -> Option<i32> {
        let start = Instant::now();
        while start.elapsed() < deadline {
            if let Some(status) = self.child.try_wait().unwrap() {
                return Some(status.code().unwrap_or(-1));
            }
            std::thread::sleep(POLL);
        }
        None
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn zfb(root: &Path) -> Command {
    let mut command = Command::new(zfb_binary!());
    command.current_dir(root);
    command
}

fn ready_port(line: &str) -> u16 {
    let url = line
        .split("http://")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or_else(|| panic!("no URL in {line:?}"));
    let port = url.rsplit_once(':').unwrap().1.trim_end_matches('/');
    port.parse()
        .unwrap_or_else(|_| panic!("no port in {line:?}"))
}

/// One HTTP/1.1 GET; returns the status and body.
fn get(port: u16, path: &str, accept: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(60)))
        .unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: localhost:{port}\r\nAccept: {accept}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let status = response
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or_else(|| panic!("no status in {response:?}"));
    let body = response
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.to_string())
        .unwrap_or_default();
    (status, body)
}

#[test]
fn dev_start_rebuild_and_404_output() {
    let _lock = CrossBinaryE2eLock::acquire();
    let dir = project();
    let root = dir.path();
    let mut server = Server::spawn(zfb(root).arg("dev").args(["--port", "0"]));
    let ready = server.wait_for_line(BOOT_DEADLINE, |line| line.contains("ready on "));
    if server.v8_off() {
        eprintln!("skipping: binary built without V8");
        return;
    }
    let ready = ready.unwrap_or_else(|| panic!("no ready line\n{}", server.logs()));

    // Start: the banner and the ready line, nothing internal.
    let stdout = server.stdout();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 2, "{}", server.logs());
    assert!(lines[0].starts_with("zfb "), "{}", server.logs());
    assert!(
        lines[0].ends_with(" dev · config zfb.config.json"),
        "{}",
        server.logs()
    );
    assert!(
        lines[1].starts_with("→ ready on http://"),
        "{}",
        server.logs()
    );
    assert!(
        lines[1].ends_with("s)"),
        "the ready line carries the startup time\n{}",
        server.logs()
    );
    for internal in ["listening on", "dev startup:", "cold-lazy", "boot-lazy"] {
        assert!(!stdout.contains(internal), "{internal}\n{}", server.logs());
    }
    let port = ready_port(&ready);

    // 404: a missing page is the project's own pages/404.tsx.
    let (status, body) = get(port, "/nope", "text/html,application/xhtml+xml,*/*;q=0.8");
    assert_eq!(status, 404, "{body}\n{}", server.logs());
    assert!(body.contains("PROJECT_404_MARKER"), "{body}");
    assert!(!body.contains("page not in cache"), "{body}");
    // A missing asset keeps the cheap dev 404 and renders nothing.
    let (status, body) = get(port, "/missing.png", "image/avif,image/webp,*/*");
    assert_eq!(status, 404);
    assert!(!body.contains("PROJECT_404_MARKER"), "{body}");

    // One line per rebuild: the changed file, the pages and the time.
    let (status, _) = get(port, "/", "text/html");
    assert_eq!(status, 200, "{}", server.logs());
    fs::write(root.join("pages/index.tsx"), INDEX.replace("v1", "v2")).unwrap();
    let rebuilt = server
        .wait_for_line(REBUILD_DEADLINE, |line| {
            line.starts_with("↻ pages/index.tsx → ")
        })
        .unwrap_or_else(|| panic!("no rebuild line\n{}", server.logs()));
    assert!(rebuilt.contains(" page"), "{rebuilt}");
    assert!(rebuilt.ends_with(" ms)"), "{rebuilt}");
    let stdout = server.stdout();
    assert!(
        stdout.lines().all(|line| line.starts_with("zfb ")
            || line.starts_with("→ ")
            || line.starts_with("↻ ")),
        "only the banner, ready and rebuild lines reach stdout\n{}",
        server.logs()
    );
}

#[test]
fn dev_verbose_shows_the_internal_startup_lines() {
    let _lock = CrossBinaryE2eLock::acquire();
    let dir = project();
    let mut server = Server::spawn(
        zfb(dir.path())
            .arg("--verbose")
            .arg("dev")
            .args(["--port", "0"]),
    );
    let ready = server.wait_for_line(BOOT_DEADLINE, |line| line.contains("ready on "));
    if server.v8_off() {
        eprintln!("skipping: binary built without V8");
        return;
    }
    ready.unwrap_or_else(|| panic!("no ready line\n{}", server.logs()));
    let stdout = server.stdout();
    assert!(stdout.contains("listening on "), "{}", server.logs());
    assert!(stdout.contains("dev startup: "), "{}", server.logs());
}

#[test]
fn a_busy_port_names_the_flags_that_fix_it() {
    let _lock = CrossBinaryE2eLock::acquire();
    let dir = project();
    let root = dir.path();
    fs::create_dir_all(root.join("dist")).unwrap();
    fs::write(root.join("dist/index.html"), "<html></html>").unwrap();
    let busy = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = busy.local_addr().unwrap().port();
    let port_arg = port.to_string();
    for command in ["dev", "preview"] {
        let mut zfb = zfb(root);
        match command {
            "dev" => zfb.arg("dev"),
            _ => zfb.arg("preview"),
        };
        let mut server = Server::spawn(zfb.args(["--port", &port_arg]));
        let code = server.wait_for_exit(BOOT_DEADLINE);
        if server.v8_off() {
            eprintln!("skipping {command}: binary built without V8");
            continue;
        }
        assert_eq!(code, Some(1), "{command}\n{}", server.logs());
        let stderr = server.stderr();
        assert!(
            stderr.contains(&format!("port {port} is already in use")),
            "{command}\n{}",
            server.logs()
        );
        assert!(
            stderr.contains("`--port 0`"),
            "{command}\n{}",
            server.logs()
        );
        let next = port.checked_add(1).unwrap_or(port - 1);
        assert!(
            stderr.contains(&format!("`--port {next}`")),
            "{command}\n{}",
            server.logs()
        );
        assert!(
            !stderr.contains("os error"),
            "the raw OS error is only shown with --verbose\n{}",
            server.logs()
        );
    }
    drop(busy);
}

#[test]
fn dev_in_a_folder_without_a_project_exits_and_creates_nothing() {
    let _lock = CrossBinaryE2eLock::acquire();
    let dir = tempfile::tempdir().unwrap();
    let mut server = Server::spawn(zfb(dir.path()).arg("dev").args(["--port", "0"]));
    let code = server.wait_for_exit(EXIT_DEADLINE);
    if server.v8_off() {
        eprintln!("skipping: binary built without V8");
        return;
    }
    assert_eq!(code, Some(1), "{}", server.logs());
    assert!(
        server.stderr().contains("no zfb project in "),
        "{}",
        server.logs()
    );
    assert!(server.stderr().contains("zfb new"), "{}", server.logs());
    let left: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert!(left.is_empty(), "dev created {left:?}\n{}", server.logs());
}
