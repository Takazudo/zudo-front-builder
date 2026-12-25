//! Dev-update E2E harness — real `zfb dev` edit→serve regression net
//! (issue #1018), extended with the lazy dev-render contract (#1027).
//!
//! ## Why this test exists
//!
//! No other test runs the real `zfb dev` binary and edits a file: the
//! crate-level dev-loop tests stub the renderer, and the existing edit
//! tests assert only status codes — a stale-serve regression (server
//! keeps answering 200 with OLD content after an edit) passes silently.
//! This harness encodes the dev render contract end-to-end: file edit
//! on disk → real `notify` watcher → orchestrator tick → V8 re-render
//! (eager own-route) or stale-mark (lazy remainder) → dev server serves
//! the NEW content over HTTP, re-rendering stale routes on first
//! request.
//!
//! ## The lazy contract under test (#1025/#1026/#1027)
//!
//! Since the #1027 activation flip, `zfb dev` defaults to LAZY
//! rendering: a watcher tick eagerly re-renders only the edited
//! entry's own routes and marks the rest of the fan-out stale; a stale
//! route re-renders on its first request (GET or HEAD), blocking the
//! request until the fresh bytes are on disk. The lazy scenarios below
//! therefore assert at TWO levels:
//!
//! - **disk-negative**: after the tick's SSE event, the stale sibling's
//!   file under `.zfb-build/dev-pages/` still holds the OLD bytes —
//!   proof the tick did NOT render it eagerly;
//! - **request-then-disk-positive**: an HTTP request serves the fresh
//!   marker and the file now holds it — proof the request itself
//!   triggered the render + write-through.
//!
//! `ZFB_DEV_EAGER=1` (the escape hatch) restores the fully-eager
//! behaviour; the second spawning test runs the original eager
//! scenarios verbatim under it and additionally proves the full
//! fan-out (the shared-component edit reaches a sibling's file on disk
//! WITHOUT any HTTP request — exactly what lazy mode must not do).
//!
//! ## Determinism strategy (no fixed-sleep assertions)
//!
//! - **Readiness** is an HTTP poll of `GET /` with a deadline — the
//!   ready banner is parsed only to discover the ephemeral port
//!   (`--port 0`), never as a readiness signal.
//! - **Watcher liveness** is proven by a handshake before any real
//!   scenario edit: subscribe to the SSE endpoint first, then write
//!   fresh-named warmup content files until the first SSE event
//!   arrives (adaptation of the FSEvents dead-window mitigation in
//!   `crates/zfb-server/tests/watch_add_confirm.rs`). Fresh names are
//!   required: re-writing one path only fires Modify, and a single
//!   write could itself land in the watcher's startup dead window.
//! - **Tick completion** is signalled by SSE events on a connection
//!   subscribed BEFORE the edit; the **assertion** is always a poll
//!   with a deadline for a unique, never-reused marker string —
//!   against HTTP for request-triggered renders, against the on-disk
//!   file for eager renders (an HTTP poll would itself trigger the
//!   lazy render and could not distinguish the two). Trailing warmup
//!   ticks can alias the SSE signal, but they can never alias a marker
//!   assertion — each scenario's marker appears exactly once, written
//!   by that scenario's edit. Disk-NEGATIVE checks are alias-immune
//!   too: in lazy mode no tick ever writes the sibling's marker to
//!   disk, only a request can.
//!
//! ## Spawn / teardown discipline (from `build_terminates.rs`)
//!
//! The binary is spawned in its own process group with stdout/stderr
//! redirected to temp files (never `Command::output()` — it deadlocks
//! on long-lived processes). `DevServerGuard` group-kills on Drop, so
//! success, assertion-failure, and watchdog-timeout paths all reap the
//! whole tree. The overall watchdog caps each test at a wall-clock
//! deadline and fails loudly with both captured logs.
//!
//! ## Concurrency
//!
//! This file contains eight spawning tests (lazy default, eager escape
//! hatch, the boot-render-window regression test, the decoy-export SSR
//! test, the reserved-punctuation route test of #5162, and the SIGTERM,
//! config-warning and atomic-save tests of #5107),
//! serialized through
//! the `SERIAL` mutex per the watch_add_confirm.rs:96 pattern — two
//! concurrent `zfb dev` boots (V8 + esbuild) would starve each other on
//! CI. Against OTHER e2e test binaries, each spawning test also acquires
//! `zfb_test_utils::CrossBinaryE2eLock` (issue #1339) — a real OS-level
//! advisory file lock (`target/.e2e-serialize.lock`, `flock`/`LockFileEx`
//! via `std::fs::File`) — BEFORE the `SERIAL` guard; see
//! `zfb-test-utils/src/cross_binary_lock.rs` for the full mechanism and
//! the lock-ordering rationale. `cargo test --workspace`'s default
//! sequential binary execution already serializes this binary against its
//! siblings today, but a parallel runner (`cargo nextest`) would not — the
//! cross-binary lock makes that guarantee explicit and real instead of an
//! implicit side effect of `cargo test`'s scheduling.

#![cfg(unix)]

use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use zfb_test_utils::{
    assert_frame_has_data, next_sse_event_name, open_sse, zfb_binary, CrossBinaryE2eLock,
};

/// Serializes the spawning tests in this file (each boots a full V8 +
/// esbuild dev session; running them concurrently would double memory
/// and CPU and produce flaky boot deadlines).
static SERIAL: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));

/// Overall wall-clock watchdog for the lazy-default test. A clean run
/// takes roughly boot (V8 + esbuild, ~10-30s debug) plus a dozen render
/// ticks; an overrun is unambiguous evidence of a hang.
const OVERALL_DEADLINE_LAZY: Duration = Duration::from_secs(280);

/// Overall watchdog for the eager escape-hatch test (original scenario
/// set only).
const OVERALL_DEADLINE_EAGER: Duration = Duration::from_secs(200);

/// Deadline for the dev server to print its ready banner and answer
/// `GET /` with 200. Boot bundles the SSR worker and renders every
/// route eagerly, so this is the slowest single phase.
const BOOT_DEADLINE: Duration = Duration::from_secs(90);

/// Per-scenario deadline for a marker to appear (in served HTTP bytes
/// or in the on-disk file) after an edit (issue spec: 30-60s window,
/// 100ms interval).
const SCENARIO_DEADLINE: Duration = Duration::from_secs(60);

/// Deadline for the watcher-live handshake and for each per-scenario
/// SSE tick signal.
const SSE_DEADLINE: Duration = Duration::from_secs(30);

const POLL_INTERVAL: Duration = Duration::from_millis(100);

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("dev-loop-basic")
}

/// Recursive directory copy (same shape as
/// `content_snapshot_no_deferred.rs`).
fn copy_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let dst_path = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir(&entry.path(), &dst_path)?;
        } else {
            fs::copy(entry.path(), dst_path)?;
        }
    }
    Ok(())
}

/// Owns the spawned `zfb dev` process. Drop group-kills the entire
/// process group, so the dev server (and anything it spawned) is
/// reaped on success, panic, and watchdog-timeout paths alike.
struct DevServerGuard {
    child: std::process::Child,
    /// PGID == child PID (the child was spawned with `process_group(0)`).
    pgid: libc::pid_t,
}

impl DevServerGuard {
    /// `Some(status)` if the dev server already exited (it must not —
    /// except for the recognized skip conditions probed at boot).
    fn try_exit_status(&mut self) -> Option<std::process::ExitStatus> {
        self.child.try_wait().expect("try_wait on `zfb dev`")
    }
}

impl Drop for DevServerGuard {
    fn drop(&mut self) {
        // Best-effort: ESRCH (already gone) is harmless.
        unsafe {
            libc::kill(-self.pgid, libc::SIGKILL);
        }
        let _ = self.child.wait();
    }
}

/// Read a captured output file back (best-effort) for failure messages.
fn read_log(p: &Path) -> String {
    fs::read_to_string(p).unwrap_or_default()
}

fn dump_logs(stdout_path: &Path, stderr_path: &Path) -> String {
    format!(
        "--- zfb dev stdout ---\n{}\n--- zfb dev stderr ---\n{}",
        read_log(stdout_path),
        read_log(stderr_path),
    )
}

/// Extract the early binding signal for startup-window regressions.
fn parse_binding_port(log: &str) -> Option<u16> {
    log.lines().find_map(|line| {
        let address = line
            .split_once("listening on ")?
            .1
            .split_whitespace()
            .next()?;
        address.rsplit_once(':')?.1.parse().ok()
    })
}

/// Extract the port from the dev ready banner, e.g.
/// `→ ready on http://localhost:34567/`. Tolerates ANSI styling around
/// the URL (digits stop at the first non-digit byte either way) and
/// skips unrelated `http://` occurrences in earlier log lines by
/// scanning every match until one yields a parseable port.
fn parse_ready_port(log: &str) -> Option<u16> {
    let mut rest = log;
    while let Some(idx) = rest.find("http://") {
        let candidate = &rest[idx + "http://".len()..];
        // Confine the colon search to this URL token: stop at the first
        // whitespace so a port-less URL can't borrow a colon from a
        // later log line.
        let token: &str = candidate.split_whitespace().next().unwrap_or("");
        if let Some(colon) = token.find(':') {
            let digits: String = token[colon + 1..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let Ok(port) = digits.parse() {
                return Some(port);
            }
        }
        rest = &rest[idx + "http://".len()..];
    }
    None
}

/// One spawned dev session: fixture root + process guard + log paths.
struct DevSession {
    root: PathBuf,
    guard: DevServerGuard,
    stdout_path: PathBuf,
    stderr_path: PathBuf,
}

impl DevSession {
    fn logs(&self) -> String {
        dump_logs(&self.stdout_path, &self.stderr_path)
    }

    /// The dev server's HTML write root — the same directory the tick
    /// fan-out, the request-time lazy renderer, and `serve_page`'s disk
    /// leg all agree on (`dev_html_root_for` in commands/dev.rs).
    fn html_root(&self) -> PathBuf {
        let parent = self.root.join(".zfb-build").join("dev-pages");
        let prefix = format!("session-{}-", self.guard.pgid);
        std::fs::read_dir(&parent)
            .expect("dev HTML sessions")
            .filter_map(Result::ok)
            .find(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
            .expect("this dev process's HTML session")
            .path()
    }
}

/// Spawn `zfb dev --port 0` over a fresh copy of the fixture, in its
/// own process group, with stdout/stderr captured to files (NEVER
/// pipes: a piped child that outgrows the ~64KB OS pipe buffer blocks
/// on write and masquerades as a hang — build_terminates.rs pattern).
fn spawn_dev(tmp: &tempfile::TempDir, extra_env: &[(&str, &str)]) -> DevSession {
    spawn_dev_with_setup(tmp, extra_env, |_| {})
}

/// [`spawn_dev`] plus a hook that runs on the copied fixture root before the
/// server boots, so a test can add pages the server must see at startup.
fn spawn_dev_with_setup(
    tmp: &tempfile::TempDir,
    extra_env: &[(&str, &str)],
    setup: impl FnOnce(&Path),
) -> DevSession {
    // macOS /tmp is a symlink to /private/tmp; notify reports canonical
    // paths, so every path the dev process and this test compare must
    // agree on the canonical form (watch_add_confirm.rs:266-271).
    let root = tmp
        .path()
        .canonicalize()
        .expect("canonicalize fixture root");
    copy_dir(&fixture_dir(), &root).expect("copy fixture into tempdir");
    setup(&root);

    let stdout_path = root.join(".zfb-dev-stdout.log");
    let stderr_path = root.join(".zfb-dev-stderr.log");
    let stdout_file = fs::File::create(&stdout_path).expect("create stdout log file");
    let stderr_file = fs::File::create(&stderr_path).expect("create stderr log file");

    let mut cmd = Command::new(zfb_binary!());
    cmd.arg("--verbose")
        .arg("dev")
        .arg("--port")
        .arg("0")
        .current_dir(&root)
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));
    // Strip any inherited lazy-render switches (codex review, #1027):
    // a shell/CI environment that exports ZFB_DEV_EAGER=1 would flip
    // the lazy-default session eager, and an inherited
    // ZFB_LAZY_DEV_RENDER=1 would override the escape-hatch session's
    // ZFB_DEV_EAGER (the precise override wins by design). Each test
    // must control the mode exclusively through `extra_env`.
    cmd.env_remove("ZFB_DEV_EAGER")
        .env_remove("ZFB_LAZY_DEV_RENDER")
        // #1188 — strip any inherited bundle-deferral opt-out so boot-lazy
        // deferral tests aren't silently disabled by the developer's shell.
        .env_remove("ZFB_DEV_DEFER_BUNDLE")
        // Test-only boot-window injection knob (#1166 Finding 2) — strip any
        // inherited value so only the test that opts in sees the slow window.
        .env_remove("ZFB_DEV_TEST_SLOW_BOOT_RENDER_MS");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    // New process group (PGID == child PID) so kill(-pgid, SIGKILL)
    // reaps the dev server plus any helper process it spawned.
    cmd.process_group(0);

    let child = cmd.spawn().expect("spawn `zfb dev`");
    let pgid = child.id() as libc::pid_t;
    DevSession {
        root,
        guard: DevServerGuard { child, pgid },
        stdout_path,
        stderr_path,
    }
}

/// Poll `url` until the body contains `needle` (and the status is 200).
/// Panics with both dev-server logs after `deadline`.
///
/// NOTE (lazy mode): each poll iteration IS a request, and a request
/// against a stale route triggers the request-time render. Use
/// [`poll_until_file_contains`] instead when the assertion must prove
/// an EAGER render (i.e. the bytes must appear without any HTTP
/// traffic to the route).
async fn poll_until_contains(
    client: &reqwest::Client,
    url: &str,
    needle: &str,
    deadline: Duration,
    phase: &str,
    session: &DevSession,
) {
    let start = Instant::now();
    let mut last_observation = String::from("(no response yet)");
    while start.elapsed() < deadline {
        match client.get(url).send().await {
            Ok(resp) => {
                let status = resp.status().as_u16();
                let body = resp.text().await.unwrap_or_default();
                if status == 200 && body.contains(needle) {
                    return;
                }
                last_observation = format!("status {status}, body:\n{body}");
            }
            Err(e) => last_observation = format!("request error: {e}"),
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
    panic!(
        "[{phase}] GET {url} did not serve a body containing {needle:?} within {}s.\n\
         Last observation: {last_observation}\n{}",
        deadline.as_secs(),
        session.logs(),
    );
}

/// Poll `url` until it answers with `status`. Panics with logs after
/// `deadline`.
async fn poll_until_status(
    client: &reqwest::Client,
    url: &str,
    status: u16,
    deadline: Duration,
    phase: &str,
    session: &DevSession,
) {
    let start = Instant::now();
    let mut last_observation = String::from("(no response yet)");
    while start.elapsed() < deadline {
        match client.get(url).send().await {
            Ok(resp) => {
                let got = resp.status().as_u16();
                if got == status {
                    return;
                }
                last_observation = format!("status {got}");
            }
            Err(e) => last_observation = format!("request error: {e}"),
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
    panic!(
        "[{phase}] GET {url} did not answer {status} within {}s.\n\
         Last observation: {last_observation}\n{}",
        deadline.as_secs(),
        session.logs(),
    );
}

/// Poll the ON-DISK file until it contains `needle` — no HTTP traffic,
/// so a success proves the tick itself wrote the bytes (eager render).
async fn poll_until_file_contains(
    path: &Path,
    needle: &str,
    deadline: Duration,
    phase: &str,
    session: &DevSession,
) {
    let start = Instant::now();
    while start.elapsed() < deadline {
        if fs::read_to_string(path)
            .map(|s| s.contains(needle))
            .unwrap_or(false)
        {
            return;
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
    panic!(
        "[{phase}] file {} did not contain {needle:?} within {}s (no HTTP \
         request was made to this route — the tick was expected to write it \
         eagerly).\nCurrent content: {:?}\n{}",
        path.display(),
        deadline.as_secs(),
        fs::read_to_string(path).unwrap_or_default(),
        session.logs(),
    );
}

/// Single-shot disk assertion: the file must NOT contain `needle`.
/// Alias-immune in lazy mode: no tick ever writes a lazily-deferred
/// route's marker to disk, only a request can — so this holds no
/// matter which tick the preceding SSE event belonged to.
fn assert_file_lacks(path: &Path, needle: &str, phase: &str, session: &DevSession) {
    let content = fs::read_to_string(path).unwrap_or_default();
    assert!(
        !content.contains(needle),
        "[{phase}] file {} already contains {needle:?} before any HTTP \
         request — the tick rendered it eagerly, which the lazy contract \
         forbids for this route.\n{}",
        path.display(),
        session.logs(),
    );
}

/// Subscribe to the dev server's SSE live-reload endpoint. Must be
/// called BEFORE the edit whose tick it is meant to observe: the
/// broadcast channel only delivers events sent after subscription.
async fn subscribe_sse(base: &str) -> reqwest::Response {
    let resp = open_sse(base).await;
    assert_eq!(
        resp.status().as_u16(),
        200,
        "SSE live-reload endpoint must answer 200"
    );
    resp
}

enum ScenarioOutcome {
    Completed,
    /// The dev binary refused to start for a recognized environmental
    /// reason (no embedded V8 / no esbuild) — skip, per the
    /// `content_snapshot_no_deferred.rs` convention.
    Skipped,
}

/// Which render contract the spawned session runs under. Drives the
/// mode-specific halves of scenario 4 (the shared-component edit):
/// eager mode proves the full fan-out reaches a sibling's disk file
/// with zero HTTP traffic; lazy mode proves the exact opposite (the
/// file stays stale until the first request).
#[derive(Clone, Copy, PartialEq, Eq)]
enum DevMode {
    Lazy,
    Eager,
}

// ---------------------------------------------------------------------------
// Test 1 — the lazy default (issue #1027): shared scenarios + the lazy
// contract block.
// ---------------------------------------------------------------------------

/// The full edit→serve loop against a real `zfb dev` process running
/// the LAZY default. One dev session, sequential scenarios (amortizes
/// the V8 + esbuild boot). Each scenario uses a unique, never-reused
/// marker so watcher edit-coalescing can never alias one scenario's
/// assertion with another's.
#[tokio::test(flavor = "multi_thread")]
async fn dev_e2e_edit_to_serve_loop() {
    // Cross-binary lock acquired BEFORE the in-binary SERIAL guard — see
    // the lock-ordering note in zfb-test-utils/src/cross_binary_lock.rs.
    let _e2e_lock = CrossBinaryE2eLock::acquire();
    let _serial = SERIAL.lock().await;

    let tmp = tempfile::tempdir().expect("create tempdir for dev-loop-basic fixture");
    let mut session = spawn_dev(&tmp, &[]);
    let pgid = session.guard.pgid;

    let scenarios = async {
        let Some((base, client)) = boot_and_handshake(&mut session).await else {
            return ScenarioOutcome::Skipped;
        };
        run_shared_scenarios(&session, &base, &client, DevMode::Lazy).await;
        run_lazy_scenarios(&session, &base, &client).await;
        ScenarioOutcome::Completed
    };
    // Bind before matching so the timed-out future (which borrows
    // `session`) is dropped before the Err arm reads the logs.
    let outcome = tokio::time::timeout(OVERALL_DEADLINE_LAZY, scenarios).await;
    match outcome {
        Ok(ScenarioOutcome::Completed) => {}
        Ok(ScenarioOutcome::Skipped) => {}
        Err(_) => {
            panic!(
                "[watchdog] dev E2E (lazy) did not finish within {}s — this indicates a \
                 hang. Process group {pgid} will be killed.\n{}",
                OVERALL_DEADLINE_LAZY.as_secs(),
                session.logs(),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Test 2 — the ZFB_DEV_EAGER=1 escape hatch (issue #1027 scenario h):
// the original eager scenarios pass verbatim, plus the eager fan-out
// disk proof that MUST fail under lazy mode.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn dev_e2e_eager_escape_hatch() {
    // Cross-binary lock acquired BEFORE the in-binary SERIAL guard — see
    // the lock-ordering note in zfb-test-utils/src/cross_binary_lock.rs.
    let _e2e_lock = CrossBinaryE2eLock::acquire();
    let _serial = SERIAL.lock().await;

    let tmp = tempfile::tempdir().expect("create tempdir for dev-loop-basic fixture");
    let mut session = spawn_dev(&tmp, &[("ZFB_DEV_EAGER", "1")]);
    let pgid = session.guard.pgid;

    let scenarios = async {
        let Some((base, client)) = boot_and_handshake(&mut session).await else {
            return ScenarioOutcome::Skipped;
        };
        run_shared_scenarios(&session, &base, &client, DevMode::Eager).await;
        ScenarioOutcome::Completed
    };
    // Bind before matching so the timed-out future (which borrows
    // `session`) is dropped before the Err arm reads the logs.
    let outcome = tokio::time::timeout(OVERALL_DEADLINE_EAGER, scenarios).await;
    match outcome {
        Ok(ScenarioOutcome::Completed) => {}
        Ok(ScenarioOutcome::Skipped) => {}
        Err(_) => {
            panic!(
                "[watchdog] dev E2E (eager escape hatch) did not finish within {}s — \
                 this indicates a hang. Process group {pgid} will be killed.\n{}",
                OVERALL_DEADLINE_EAGER.as_secs(),
                session.logs(),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Test 3 — the boot-render missed-edit window (issue #1166 Finding 2).
//
// Before the watch-first fix, the notify watcher was registered only AFTER
// the deferred eager boot render finished. A source edit saved in the
// post-bind / pre-watcher window was observed by NOBODY, so the dev server
// kept serving the pre-edit output until the next FS event.
//
// This test holds the boot render at a release-file barrier
// (`ZFB_DEV_TEST_BOOT_RENDER_RELEASE_FILE`; the boot hook blocks with the
// watch ALREADY registered until the test creates the file), edits a
// content file while it is held, releases it, and asserts the edited route
// eventually serves the NEW marker — proving the edit was buffered by
// notify and drained by the loop, not lost. (Until #5224 the window was a
// fixed 5 s `ZFB_DEV_TEST_SLOW_BOOT_RENDER_MS` sleep.)
//
// Falsifiability: revert the watch-first ordering (register the watch only
// after the boot render). Then the in-window edit lands before any watch
// exists, notify buffers nothing, and the boot render renders the OLD
// boot-time content snapshot. No watcher tick ever fires for that edit, so
// the route keeps serving the OLD marker and the assertion times out.
// (The boot render uses the boot-time bundled snapshot — scenario 2 in this
// file documents that only a per-tick renderer reload picks up an edit — so
// the ONLY way the new marker reaches disk is a watcher tick.)
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn dev_e2e_edit_during_boot_render_window_is_observed() {
    // Cross-binary lock acquired BEFORE the in-binary SERIAL guard — see
    // the lock-ordering note in zfb-test-utils/src/cross_binary_lock.rs.
    let _e2e_lock = CrossBinaryE2eLock::acquire();
    let _serial = SERIAL.lock().await;

    let tmp = tempfile::tempdir().expect("create tempdir for dev-loop-basic fixture");
    // Outside the watched project, so releasing it is not a watcher event.
    let barrier_dir = tempfile::tempdir().expect("create release-file tempdir");
    let boot_render = zfb_test_utils::ReleaseBarrier::new(
        barrier_dir.path(),
        "ZFB_DEV_TEST_BOOT_RENDER_RELEASE_FILE",
        "boot render",
    );
    // Eager mode: the boot render is the eager `initial_build`, so the
    // window straddles a real render. The watch is registered BEFORE the
    // held boot render (it is the first thing `run_with_boot` does), so an
    // edit made while the server is up but the render has not landed is in
    // exactly the window Finding 2 is about.
    let mut session = spawn_dev(&tmp, &[("ZFB_DEV_EAGER", "1"), boot_render.env()]);
    let pgid = session.guard.pgid;

    let body = async {
        // Phase A/B: discover the port from the listening banner (printed right
        // after a successful bind, BEFORE the deferred boot hook's sleep)
        // and confirm the server is actually serving.
        let boot_start = Instant::now();
        let port = loop {
            if let Some(status) = session.guard.try_exit_status() {
                let combined = format!(
                    "{}{}",
                    read_log(&session.stdout_path),
                    read_log(&session.stderr_path)
                );
                if zfb_test_utils::skip_if_v8_off("dev_serve_e2e", &combined) {
                    eprintln!(
                        "[dev_serve_e2e] `zfb dev` exited with a known-skip indicator; \
                         skipping test.\n{}",
                        session.logs(),
                    );
                    return ScenarioOutcome::Skipped;
                }
                panic!(
                    "`zfb dev` exited prematurely (status {status:?}) before the listening \
                     banner.\n{}",
                    session.logs(),
                );
            }
            if let Some(port) = parse_binding_port(&read_log(&session.stdout_path)) {
                break port;
            }
            assert!(
                boot_start.elapsed() < BOOT_DEADLINE,
                "`zfb dev` did not print a parseable listening banner within {}s.\n{}",
                BOOT_DEADLINE.as_secs(),
                session.logs(),
            );
            tokio::time::sleep(POLL_INTERVAL).await;
        };
        let base = format!("http://localhost:{port}");
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(5))
            .build()
            .expect("build reqwest client");

        // Confirm we are inside the pre-render window: the boot hook reports
        // that it is held, so `GET /posts/a/` serves the controlled dev body
        // and NOT the V1 marker. This both proves the server is up and pins
        // the edit below to the real window. (The watch is registered before
        // the hold, so it is already live here.)
        boot_render
            .wait_until_held(&session.stderr_path, BOOT_DEADLINE)
            .await
            .unwrap_or_else(|error| panic!("{error}\n{}", session.logs()));
        let page_url = format!("{base}/posts/a/");
        let window_open = Instant::now();
        let mut confirmed_pre_render = false;
        while window_open.elapsed() < BOOT_DEADLINE {
            match client.get(&page_url).send().await {
                Ok(resp) => {
                    let body = resp.text().await.unwrap_or_default();
                    // The boot snapshot has NOT been rendered yet, so the V1
                    // marker cannot be on disk. If it is anyway, carry on to
                    // the edit; the final assertions still decide.
                    if !body.contains("V1-MARKER-A") {
                        confirmed_pre_render = true;
                    }
                    break;
                }
                Err(_) => tokio::time::sleep(POLL_INTERVAL).await,
            }
        }

        // Edit a.md IN THE WINDOW: rewrite the body with a fresh marker
        // (truncate + write, the editor-save shape). With the watch-first
        // fix this Modify is buffered by notify even though the boot render
        // has not finished; the loop drains it once the render lands.
        let a_md = session.root.join("content/posts/a.md");
        fs::write(
            &a_md,
            "---\ntitle: Alpha\ndate: 2026-01-01\n---\n\nV3-WINDOW-MARKER-A body for the alpha post.\n",
        )
        .expect("edit a.md body during the boot-render window");
        boot_render.release();

        // The authoritative assertion: the edited route eventually serves
        // the NEW marker. This can ONLY happen via a watcher tick (the boot
        // render renders the OLD boot-time snapshot), so a pass proves the
        // in-window edit was observed. Polling issues real requests, which
        // is fine: the marker still only reaches disk through a tick.
        poll_until_contains(
            &client,
            &page_url,
            "V3-WINDOW-MARKER-A",
            SCENARIO_DEADLINE,
            "boot-render-window edit",
            &session,
        )
        .await;

        // Sanity: the stale V1 marker must be gone from the served body —
        // the tick re-rendered the route, it didn't merely append.
        match client.get(&page_url).send().await {
            Ok(resp) => {
                let served = resp.text().await.unwrap_or_default();
                assert!(
                    !served.contains("V1-MARKER-A"),
                    "the route still serves the pre-edit V1 marker after the in-window \
                     edit was observed (pre_render_confirmed={confirmed_pre_render}).\n{}",
                    session.logs(),
                );
            }
            Err(e) => panic!("final GET {page_url} failed: {e}\n{}", session.logs()),
        }

        ScenarioOutcome::Completed
    };

    let outcome = tokio::time::timeout(OVERALL_DEADLINE_EAGER, body).await;
    match outcome {
        Ok(ScenarioOutcome::Completed) | Ok(ScenarioOutcome::Skipped) => {}
        Err(_) => {
            panic!(
                "[watchdog] dev E2E (boot-render window edit) did not finish within {}s — \
                 a hang, or the in-window edit was never observed (Finding 2 regression). \
                 Process group {pgid} will be killed.\n{}",
                OVERALL_DEADLINE_EAGER.as_secs(),
                session.logs(),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Test 4 — decoy export-syntax strings in a route's SSR body (issue
// #1715, Dev Wrapper Module confirm pass).
//
// The pre-#1713 splice-based dev content-trace wrapper text-searched the
// COMPILED BUNDLE for the literal substrings "export default" and
// " as default" to locate the real default-export statement it needed to
// rewrite. `pages/js-syntax-note.tsx` is a route whose own rendered
// content is prose ABOUT JS export syntax, so its compiled bundle
// contains those exact substrings twice: once as the actual
// `export { ... as default }` statement the old rewrite hunted for, and
// once inside this route's rendered HTML string literal — precisely the
// shape a naive text search could latch onto incorrectly and corrupt.
// The wrapper-as-module design (#1713) never text-searches the bundle at
// all (it imports the untouched inner bundle as a real ESM module), so
// this route's decoy content must be fully inert: it serves its real
// body unchanged, and the rest of the dev session (which shares the same
// wrapped bundle) keeps serving correctly alongside it.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn dev_e2e_decoy_export_syntax_strings_in_ssr_body_do_not_confuse_wrapper() {
    // Cross-binary lock acquired BEFORE the in-binary SERIAL guard — see
    // the lock-ordering note in zfb-test-utils/src/cross_binary_lock.rs.
    let _e2e_lock = CrossBinaryE2eLock::acquire();
    let _serial = SERIAL.lock().await;

    let tmp = tempfile::tempdir().expect("create tempdir for dev-loop-basic fixture");
    let mut session = spawn_dev(&tmp, &[]);
    let pgid = session.guard.pgid;

    let body = async {
        let Some((base, client)) = boot_and_handshake(&mut session).await else {
            return ScenarioOutcome::Skipped;
        };
        let decoy_url = format!("{base}/js-syntax-note/");

        // The boot render is eager (the boot latch, #1025), so the decoy
        // route is already rendered by the time the handshake completes;
        // poll anyway for the same reason every other scenario here does
        // (warmup ticks may still be settling).
        poll_until_contains(
            &client,
            &decoy_url,
            "export default",
            SCENARIO_DEADLINE,
            "decoy route serves the \"export default\" literal",
            &session,
        )
        .await;

        // The route was already proven to contain "export default" above
        // (via poll_until_contains, which also proved status 200); a
        // single follow-up GET is enough to check the second literal —
        // no further render can have happened without an edit.
        match client.get(&decoy_url).send().await {
            Ok(resp) => {
                let served = resp.text().await.unwrap_or_default();
                assert!(
                    served.contains(" as default"),
                    "decoy route body lost the \" as default\" literal — served body:\n{served}\n{}",
                    session.logs(),
                );
            }
            Err(e) => panic!("final GET {decoy_url} failed: {e}\n{}", session.logs()),
        }

        // The rest of the dev session — sharing the same wrapped bundle —
        // must keep serving and tracing correctly alongside the decoy
        // route: proof the decoy substrings never confused which real
        // default export the wrapper's ESM import resolves to, nor which
        // route the content-trace drain attributes a render to.
        poll_until_contains(
            &client,
            &format!("{base}/posts/a/"),
            "V1-MARKER-A",
            SCENARIO_DEADLINE,
            "sibling route /posts/a/ still serves correctly alongside the decoy route",
            &session,
        )
        .await;
        poll_until_contains(
            &client,
            &format!("{base}/"),
            "dev-loop-basic",
            SCENARIO_DEADLINE,
            "index route still serves correctly alongside the decoy route",
            &session,
        )
        .await;

        // Prove the content-trace mechanism itself is unconfused, not just
        // serving: a frontmatter edit must still reach the index listing
        // (the same invalidation path scenario 3 in run_shared_scenarios
        // exercises), with the decoy bundle in play the whole time.
        let sse = subscribe_sse(&base).await;
        fs::write(
            session.root.join("content/posts/a.md"),
            "---\ntitle: DECOY-CONFIRM-TITLE-A\ndate: 2026-01-01\n---\n\n\
             V2-MARKER-A body for the alpha post.\n",
        )
        .expect("edit a.md frontmatter");
        let ev = next_sse_event_name(sse, SSE_DEADLINE)
            .await
            .expect("read SSE stream after frontmatter edit");
        assert_eq!(
            ev.as_deref(),
            Some("page"),
            "a frontmatter edit must broadcast an SSE `page` event even with the decoy \
             route present.\n{}",
            session.logs(),
        );
        poll_until_contains(
            &client,
            &format!("{base}/"),
            "DECOY-CONFIRM-TITLE-A",
            SCENARIO_DEADLINE,
            "frontmatter edit still reaches the index listing alongside the decoy route",
            &session,
        )
        .await;

        ScenarioOutcome::Completed
    };

    let outcome = tokio::time::timeout(OVERALL_DEADLINE_EAGER, body).await;
    match outcome {
        Ok(ScenarioOutcome::Completed) | Ok(ScenarioOutcome::Skipped) => {}
        Err(_) => {
            panic!(
                "[watchdog] dev E2E (decoy export-syntax strings) did not finish within {}s — \
                 this indicates a hang. Process group {pgid} will be killed.\n{}",
                OVERALL_DEADLINE_EAGER.as_secs(),
                session.logs(),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Test 5 — static and SSR routes whose filenames carry reserved punctuation
// (#5162). The page router matches the canonically encoded spelling (#5161);
// the dev static waterfall and the SSR admission (which matches the decoded
// path against the raw template) must both reach the page for either
// spelling of the request.
// ---------------------------------------------------------------------------

fn write_marker_page(path: &Path, marker: &str, ssr: bool) {
    fs::create_dir_all(path.parent().unwrap()).expect("create page dir");
    let prerender = if ssr {
        "export const prerender = false;\n"
    } else {
        ""
    };
    fs::write(
        path,
        format!(
            "{prerender}export default function Page() {{\n  return (\n    <html lang=\"en\">\n      \
             <head><meta charset=\"utf-8\" /><title>{marker}</title></head>\n      \
             <body><p>{marker}</p></body>\n    </html>\n  );\n}}\n"
        ),
    )
    .expect("write marker page");
}

#[tokio::test(flavor = "multi_thread")]
async fn dev_e2e_reserved_punctuation_static_and_ssr_routes() {
    let _e2e_lock = CrossBinaryE2eLock::acquire();
    let _serial = SERIAL.lock().await;

    let tmp = tempfile::tempdir().expect("create tempdir for dev-loop-basic fixture");
    let mut session = spawn_dev_with_setup(&tmp, &[], |root| {
        let pages = root.join("pages");
        for (file, marker) in [
            ("a+b.tsx", "PUNCT_PLUS"),
            ("a,b.tsx", "PUNCT_COMMA"),
            ("a b+.tsx", "PUNCT_SPACE_PLUS"),
        ] {
            write_marker_page(&pages.join(file), marker, false);
        }
        write_marker_page(&pages.join("ssr-punct/a+b.tsx"), "PUNCT_SSR_PLUS", true);
    });
    let pgid = session.guard.pgid;

    let body = async {
        let Some((base, client)) = boot_and_handshake(&mut session).await else {
            return ScenarioOutcome::Skipped;
        };
        for (url, marker) in [
            ("/a+b/", "PUNCT_PLUS"),
            ("/a%2Bb/", "PUNCT_PLUS"),
            ("/a,b/", "PUNCT_COMMA"),
            ("/a%2Cb/", "PUNCT_COMMA"),
            ("/a%20b%2B/", "PUNCT_SPACE_PLUS"),
            ("/a b+/", "PUNCT_SPACE_PLUS"),
        ] {
            poll_until_contains(
                &client,
                &format!("{base}{url}"),
                marker,
                SCENARIO_DEADLINE,
                &format!("static route {url}"),
                &session,
            )
            .await;
        }
        for url in ["/ssr-punct/a+b", "/ssr-punct/a%2Bb"] {
            poll_until_contains(
                &client,
                &format!("{base}{url}"),
                "PUNCT_SSR_PLUS",
                SCENARIO_DEADLINE,
                &format!("dev SSR route {url}"),
                &session,
            )
            .await;
        }
        ScenarioOutcome::Completed
    };

    let outcome = tokio::time::timeout(OVERALL_DEADLINE_EAGER, body).await;
    match outcome {
        Ok(ScenarioOutcome::Completed) | Ok(ScenarioOutcome::Skipped) => {}
        Err(_) => {
            panic!(
                "[watchdog] dev E2E (reserved punctuation routes) did not finish within {}s — \
                 this indicates a hang. Process group {pgid} will be killed.\n{}",
                OVERALL_DEADLINE_EAGER.as_secs(),
                session.logs(),
            );
        }
    }
}

/// cli-4 (#5342): a `prerender = false` page is not an SSG route, so an
/// edit to it used to stale nothing and broadcast nothing: a tab on it
/// never reloaded, also not after fixing a throw. A throw answered a
/// browser with plain text and printed nothing in the terminal. Checked on
/// the wire (SSE events, status, content type, body) because that is what
/// the tab acts on; the overlay itself is covered in router-chromium.
#[tokio::test(flavor = "multi_thread")]
async fn dev_e2e_request_time_page_error_reaches_the_tab_and_clears() {
    let _e2e_lock = CrossBinaryE2eLock::acquire();
    let _serial = SERIAL.lock().await;

    let tmp = tempfile::tempdir().expect("create tempdir for dev-loop-basic fixture");
    let mut session = spawn_dev_with_setup(&tmp, &[], |root| {
        write_marker_page(&root.join("pages/live.tsx"), "LIVE_SSR_V1", true);
    });
    let pgid = session.guard.pgid;

    let body = async {
        let Some((base, client)) = boot_and_handshake(&mut session).await else {
            return ScenarioOutcome::Skipped;
        };
        let url = format!("{base}/live");
        poll_until_contains(
            &client,
            &url,
            "LIVE_SSR_V1",
            SCENARIO_DEADLINE,
            "SSR page",
            &session,
        )
        .await;

        let page = session.root.join("pages/live.tsx");
        let sse = subscribe_sse(&base).await;
        fs::write(
            &page,
            "export const prerender = false;\nexport default function Page() {\n  \
             throw new Error(\"LIVE_SSR_BOOM <b>x</b>\");\n}\n",
        )
        .expect("break the SSR page");
        let ev = next_sse_event_name(sse, SSE_DEADLINE)
            .await
            .expect("read SSE stream after breaking the SSR page");
        assert_eq!(
            ev.as_deref(),
            Some("page"),
            "editing a request-time page must reload its tab.\n{}",
            session.logs()
        );

        let start = Instant::now();
        let (html_status, html_type, html) = loop {
            let response = client
                .get(&url)
                .header("accept", "text/html,application/xhtml+xml")
                .send()
                .await
                .expect("GET the broken SSR page as a browser");
            let status = response.status().as_u16();
            let content_type = response
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_string();
            let text = response.text().await.unwrap_or_default();
            if status == 500 || start.elapsed() > SCENARIO_DEADLINE {
                break (status, content_type, text);
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        };
        assert!(
            html_status == 500
                && html_type.starts_with("text/html")
                && html.contains("LIVE_SSR_BOOM &lt;b&gt;x&lt;/b&gt;")
                && !html.contains("<b>x</b>")
                && html.contains("/__zfb/livereload.js"),
            "a browser gets the escaped dev error page with live reload: \
             {html_status} {html_type}\n{html}\n{}",
            session.logs()
        );
        let response = client
            .get(&url)
            .header("accept", "application/json")
            .send()
            .await
            .expect("GET the broken SSR page as fetch()");
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        let text = response.text().await.unwrap_or_default();
        assert!(
            status == 500
                && content_type.starts_with("text/plain")
                && text.starts_with("[zfb-runtime] "),
            "a request that does not want HTML keeps the runtime's answer: \
             {status} {content_type}\n{text}"
        );
        let printed = read_log(&session.stderr_path)
            .matches("request-time render failed for /live")
            .count();
        assert_eq!(
            printed,
            1,
            "the failure is printed once for both requests\n{}",
            session.logs()
        );

        let sse = subscribe_sse(&base).await;
        write_marker_page(&page, "LIVE_SSR_V2", true);
        let ev = next_sse_event_name(sse, SSE_DEADLINE)
            .await
            .expect("read SSE stream after fixing the SSR page");
        assert_eq!(
            ev.as_deref(),
            Some("page"),
            "fixing the page must reload the tab showing its error page.\n{}",
            session.logs()
        );
        poll_until_contains(
            &client,
            &url,
            "LIVE_SSR_V2",
            SCENARIO_DEADLINE,
            "fixed SSR page",
            &session,
        )
        .await;
        ScenarioOutcome::Completed
    };

    let outcome = tokio::time::timeout(OVERALL_DEADLINE_EAGER, body).await;
    match outcome {
        Ok(ScenarioOutcome::Completed) | Ok(ScenarioOutcome::Skipped) => {}
        Err(_) => {
            panic!(
                "[watchdog] dev E2E (request-time page error) did not finish within {}s — \
                 this indicates a hang. Process group {pgid} will be killed.\n{}",
                OVERALL_DEADLINE_EAGER.as_secs(),
                session.logs(),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Boot + handshake
// ---------------------------------------------------------------------------

/// Phases A-C: ready-banner port discovery, HTTP readiness, and the
/// watcher-live handshake. Returns `None` when the binary exited with a
/// recognized environmental skip indicator.
async fn boot_and_handshake(session: &mut DevSession) -> Option<(String, reqwest::Client)> {
    // ------------------------------------------------------------------
    // Phase A: discover the ephemeral port from the ready banner.
    //
    // The banner is parsed ONLY for the port number. Readiness itself is
    // proven by the HTTP poll in phase B.
    // ------------------------------------------------------------------
    let boot_start = Instant::now();
    let port = loop {
        if let Some(status) = session.guard.try_exit_status() {
            let combined = format!(
                "{}{}",
                read_log(&session.stdout_path),
                read_log(&session.stderr_path)
            );
            if zfb_test_utils::skip_if_v8_off("dev_serve_e2e", &combined) {
                eprintln!(
                    "[dev_serve_e2e] `zfb dev` exited with a known-skip indicator \
                     (V8/esbuild unavailable); skipping test.\n{}",
                    session.logs(),
                );
                return None;
            }
            panic!(
                "`zfb dev` exited prematurely (status {status:?}) before printing the \
                 ready banner.\n{}",
                session.logs(),
            );
        }
        if let Some(port) = parse_ready_port(&read_log(&session.stdout_path)) {
            assert_ne!(
                port,
                0,
                "ready banner printed port 0 — the `--port 0` actual-bound-port fix \
                 (#1018) regressed: the banner must echo listener.local_addr(), not \
                 the requested port.\n{}",
                session.logs(),
            );
            break port;
        }
        assert!(
            boot_start.elapsed() < BOOT_DEADLINE,
            "`zfb dev` did not print a parseable ready banner within {}s.\n{}",
            BOOT_DEADLINE.as_secs(),
            session.logs(),
        );
        tokio::time::sleep(POLL_INTERVAL).await;
    };
    // Connect via `localhost` — the same name `zfb dev` resolved to pick
    // its bind address. Hard-coding 127.0.0.1 would target the wrong
    // address family on IPv6-only hosts where `resolve_addr` falls back
    // to binding ::1 (reqwest/hyper tries every resolved address, so
    // this matches whichever family the listener actually bound).
    let base = format!("http://localhost:{port}");

    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .build()
        .expect("build reqwest client");

    // ------------------------------------------------------------------
    // Phase B: readiness — HTTP-poll GET / until 200 (same pattern as
    // tests/smoke/node-free/run.sh, minus the shell).
    // ------------------------------------------------------------------
    {
        let start = Instant::now();
        loop {
            match client.get(format!("{base}/")).send().await {
                Ok(resp) if resp.status().as_u16() == 200 => break,
                _ => {}
            }
            assert!(
                start.elapsed() < BOOT_DEADLINE,
                "GET / never answered 200 within {}s after the ready banner.\n{}",
                BOOT_DEADLINE.as_secs(),
                session.logs(),
            );
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    // ------------------------------------------------------------------
    // Phase C: watcher-live handshake.
    //
    // Subscribe to SSE FIRST, then write fresh-named warmup content
    // files until the first SSE event arrives — proving the watch
    // stream is past its startup dead window before any real scenario
    // edit (watch_add_confirm.rs:334-391 adaptation, out-of-process).
    // Warmup slugs (`__warmup-N`) never collide with asserted routes.
    //
    // Lazy-mode note: a warmup CREATE tick renders nothing eagerly —
    // its SSE `page` event exists only because `pages_stale` is part of
    // the event gate (#1027). The handshake therefore doubles as an
    // end-to-end check of the stale-tick → SSE path: if the gate
    // regresses, no warmup event ever arrives and this handshake fails
    // the whole test fast.
    // ------------------------------------------------------------------
    {
        let sse = subscribe_sse(&base).await;
        let stop = Arc::new(AtomicBool::new(false));
        let writer = {
            let root = session.root.to_path_buf();
            let stop = Arc::clone(&stop);
            tokio::spawn(async move {
                let mut i = 0u32;
                while !stop.load(Ordering::SeqCst) {
                    let warmup = root.join(format!("content/posts/__warmup-{i}.md"));
                    let _ = fs::write(
                        &warmup,
                        format!("---\ntitle: warmup {i}\n---\n\nwarmup body {i}\n"),
                    );
                    i += 1;
                    tokio::time::sleep(Duration::from_millis(400)).await;
                }
            })
        };
        let first = next_sse_event_name(sse, SSE_DEADLINE)
            .await
            .expect("read SSE stream during watcher-live handshake");
        stop.store(true, Ordering::SeqCst);
        let _ = writer.await;
        assert!(
            first.is_some(),
            "watcher never became live: no warmup-induced SSE event within {}s \
             (either the watch stream never started delivering events, or — in \
             lazy mode — a stale-marking tick no longer reaches the SSE `page` \
             gate, #1027).\n{}",
            SSE_DEADLINE.as_secs(),
            session.logs(),
        );
    }

    Some((base, client))
}

// ---------------------------------------------------------------------------
// Scenarios 1-5 — shared between the lazy default and the eager escape
// hatch (the "original eager scenarios" of #1018; they must pass
// verbatim under both contracts).
// ---------------------------------------------------------------------------

async fn run_shared_scenarios(
    session: &DevSession,
    base: &str,
    client: &reqwest::Client,
    mode: DevMode,
) {
    // ------------------------------------------------------------------
    // Scenario 1 — baseline: both fixture routes serve their V1 body
    // markers and the feed serves the fixture titles (the boot render
    // is eager in BOTH modes — lazy mode keeps the initial build eager
    // via the boot latch, #1025). Polled (not single-shot) because
    // warmup ticks may still be re-rendering when we get here.
    // ------------------------------------------------------------------
    poll_until_contains(
        client,
        &format!("{base}/posts/a/"),
        "V1-MARKER-A",
        SCENARIO_DEADLINE,
        "scenario 1: baseline /posts/a/",
        session,
    )
    .await;
    poll_until_contains(
        client,
        &format!("{base}/posts/b/"),
        "V1-MARKER-B",
        SCENARIO_DEADLINE,
        "scenario 1: baseline /posts/b/",
        session,
    )
    .await;
    poll_until_contains(
        client,
        &format!("{base}/feed.xml"),
        "Beta",
        SCENARIO_DEADLINE,
        "scenario 1: baseline /feed.xml lists post titles",
        session,
    )
    .await;

    // ------------------------------------------------------------------
    // Scenario 2 — body edit: rewrite a.md's body in place (truncate +
    // write, the editor-save shape) and require the NEW marker in the
    // served HTML. This is the stale-serve regression this harness
    // exists to catch: before the per-tick renderer reload fix the
    // server kept answering 200 with the V1 body forever.
    //
    // #1027 (d): the edited entry's OWN route renders eagerly in BOTH
    // modes (in lazy mode it is the tick's eager set). Proven by a DISK
    // poll — the marker must reach the file with zero HTTP traffic to
    // the route; an HTTP poll could not distinguish eager from lazy
    // because the request itself would trigger the render.
    // ------------------------------------------------------------------
    {
        let sse = subscribe_sse(base).await;
        fs::write(
            session.root.join("content/posts/a.md"),
            "---\ntitle: Alpha\ndate: 2026-01-01\n---\n\nV2-MARKER-A body for the alpha post.\n",
        )
        .expect("edit a.md body");
        // Issue #2239 (Sub of the SSE Data Frame epic #2237): strict,
        // wire-level assertion that this frame carries a non-empty
        // `data:` line — the process-e2e proxy for the empty-payload
        // guard in `crates/zfb-server/src/livereload.rs`
        // (`ReloadEvent::data()` / `sse_response`, fixed in #2238). If
        // that guard ever regresses, axum silently drops the `data:`
        // line for `Page`/`Css` events and `assert_frame_has_data`
        // panics here instead of the regression passing unnoticed
        // through `next_sse_event_name`'s tolerant name-only scan (as
        // every other scenario in this file still uses).
        let ev = assert_frame_has_data(sse, SSE_DEADLINE)
            .await
            .expect("read SSE stream after body edit");
        // A trailing warmup tick could in principle deliver the first
        // event on this connection, but every tick that re-renders or
        // stales pages emits `page` first (outcome_to_events ordering),
        // so the name assertion holds either way; the marker polls
        // below are the authoritative assertions.
        assert_eq!(
            ev.as_deref(),
            Some("page"),
            "a content body edit must broadcast an SSE `page` event.\n{}",
            session.logs(),
        );
        poll_until_file_contains(
            &session.html_root().join("posts/a/index.html"),
            "V2-MARKER-A",
            SCENARIO_DEADLINE,
            "scenario 2: body edit eagerly renders the edited entry's own route",
            session,
        )
        .await;
        poll_until_contains(
            client,
            &format!("{base}/posts/a/"),
            "V2-MARKER-A",
            SCENARIO_DEADLINE,
            "scenario 2: body edit /posts/a/",
            session,
        )
        .await;
    }

    // ------------------------------------------------------------------
    // Scenario 3 — frontmatter edit: change a.md's title (used by the
    // index listing) and require the index page to reflect it. Eager
    // mode re-renders the full fan-out; lazy mode marks the index stale
    // and the HTTP poll's own GET triggers the request-time render.
    // ------------------------------------------------------------------
    {
        let sse = subscribe_sse(base).await;
        fs::write(
            session.root.join("content/posts/a.md"),
            "---\ntitle: V3-TITLE-MARKER-A\ndate: 2026-01-01\n---\n\n\
             V2-MARKER-A body for the alpha post.\n",
        )
        .expect("edit a.md frontmatter");
        let ev = next_sse_event_name(sse, SSE_DEADLINE)
            .await
            .expect("read SSE stream after frontmatter edit");
        assert_eq!(
            ev.as_deref(),
            Some("page"),
            "a frontmatter edit must broadcast an SSE `page` event.\n{}",
            session.logs(),
        );
        poll_until_contains(
            client,
            &format!("{base}/"),
            "V3-TITLE-MARKER-A",
            SCENARIO_DEADLINE,
            "scenario 3: frontmatter edit reaches index listing",
            session,
        )
        .await;
    }

    // ------------------------------------------------------------------
    // Scenario 4 — shared component edit: rewrite the .tsx module both
    // pages import and require BOTH routes to reflect the new marker.
    //
    // This is where the two contracts diverge (#1027 b/h), so the disk
    // assertion is mode-specific:
    //
    // - Eager: the tick's full fan-out must push the marker into the
    //   sibling's file with ZERO HTTP traffic to it — the escape-hatch
    //   guarantee. This disk poll FAILS under lazy mode (the file would
    //   stay stale forever without a request), so it doubles as the
    //   discriminator proving ZFB_DEV_EAGER=1 actually flipped the
    //   contract.
    // - Lazy: a `.tsx` tick has no content hint, so it renders NOTHING
    //   eagerly; the sibling's file must still hold the old bytes after
    //   the tick's SSE event, and only the first request makes it
    //   fresh (write-through asserted on disk afterwards).
    // ------------------------------------------------------------------
    {
        let sibling_file = session.html_root().join("posts/b/index.html");
        let sse = subscribe_sse(base).await;
        fs::write(
            session.root.join("components/shared-note.tsx"),
            "export function SharedNote() {\n  \
             return <p data-testid=\"shared-note\">SHARED-MARKER-V4</p>;\n}\n",
        )
        .expect("edit shared component");
        let ev = next_sse_event_name(sse, SSE_DEADLINE)
            .await
            .expect("read SSE stream after component edit");
        // Lazy mode: the tick writes no pages — the `page` event exists
        // purely because `pages_stale` is in the SSE gate (#1027).
        assert_eq!(
            ev.as_deref(),
            Some("page"),
            "a shared-component edit must broadcast an SSE `page` event \
             (in lazy mode via the pages_stale gate).\n{}",
            session.logs(),
        );
        match mode {
            DevMode::Eager => {
                poll_until_file_contains(
                    &sibling_file,
                    "SHARED-MARKER-V4",
                    SCENARIO_DEADLINE,
                    "scenario 4 (eager): component edit fans out to /posts/b/ on disk \
                     without any HTTP request",
                    session,
                )
                .await;
            }
            DevMode::Lazy => {
                assert_file_lacks(
                    &sibling_file,
                    "SHARED-MARKER-V4",
                    "scenario 4 (lazy): sibling file must stay stale until requested",
                    session,
                );
            }
        }
        poll_until_contains(
            client,
            &format!("{base}/"),
            "SHARED-MARKER-V4",
            SCENARIO_DEADLINE,
            "scenario 4: component edit reaches index",
            session,
        )
        .await;
        poll_until_contains(
            client,
            &format!("{base}/posts/b/"),
            "SHARED-MARKER-V4",
            SCENARIO_DEADLINE,
            "scenario 4: component edit reaches /posts/b/",
            session,
        )
        .await;
        if mode == DevMode::Lazy {
            // Write-through: the request that served the marker also
            // wrote it back to the html root (#1024 unified write path).
            let on_disk = fs::read_to_string(&sibling_file).unwrap_or_default();
            assert!(
                on_disk.contains("SHARED-MARKER-V4"),
                "scenario 4 (lazy): the request-time render must write through \
                 to {} — got:\n{on_disk}\n{}",
                sibling_file.display(),
                session.logs(),
            );
        }
    }

    // ------------------------------------------------------------------
    // Scenario 5 — negative guard: the never-edited post still serves
    // 200 with its original body, and no marker bled across routes.
    // Single-shot: scenario 4 already proved /posts/b/'s latest render
    // landed, so there is no tick left in flight for this route.
    // ------------------------------------------------------------------
    {
        let resp = client
            .get(format!("{base}/posts/b/"))
            .send()
            .await
            .expect("GET /posts/b/ for negative guard");
        assert_eq!(
            resp.status().as_u16(),
            200,
            "untouched route /posts/b/ must still answer 200"
        );
        let body = resp.text().await.unwrap_or_default();
        assert!(
            body.contains("V1-MARKER-B"),
            "untouched route /posts/b/ must still serve its original body marker; \
             got:\n{body}\n{}",
            session.logs(),
        );
        assert!(
            !body.contains("V2-MARKER-A"),
            "/posts/b/ must not contain a.md's body marker (cross-route bleed); \
             got:\n{body}",
        );
    }
}

// ---------------------------------------------------------------------------
// Scenarios 6-10 — the lazy contract block (#1027 a/c/f/g/e). Only run
// under the lazy default.
// ---------------------------------------------------------------------------

async fn run_lazy_scenarios(session: &DevSession, base: &str, client: &reqwest::Client) {
    let html_root = session.html_root();

    // ------------------------------------------------------------------
    // Scenario 6 (#1027 a) — frontmatter edit, stale sibling: editing
    // a.md's title eagerly re-renders only a's own routes; the index
    // (which lists the title) is marked stale. After the tick's SSE
    // event the index file on disk must still hold the OLD title
    // (disk-negative, alias-immune), and the first GET serves the new
    // one — the poll's first iteration after the stale mark commits IS
    // that first request-triggered render.
    // ------------------------------------------------------------------
    {
        let index_file = html_root.join("index.html");
        let sse = subscribe_sse(base).await;
        fs::write(
            session.root.join("content/posts/a.md"),
            "---\ntitle: V5-LAZY-TITLE-A\ndate: 2026-01-01\n---\n\n\
             V2-MARKER-A body for the alpha post.\n",
        )
        .expect("edit a.md frontmatter (lazy scenario)");
        let ev = next_sse_event_name(sse, SSE_DEADLINE)
            .await
            .expect("read SSE stream after lazy frontmatter edit");
        assert_eq!(
            ev.as_deref(),
            Some("page"),
            "a frontmatter edit must broadcast an SSE `page` event even when \
             the affected sibling routes are only marked stale (#1027).\n{}",
            session.logs(),
        );
        assert_file_lacks(
            &index_file,
            "V5-LAZY-TITLE-A",
            "scenario 6: index file must stay stale until requested",
            session,
        );
        poll_until_contains(
            client,
            &format!("{base}/"),
            "V5-LAZY-TITLE-A",
            SCENARIO_DEADLINE,
            "scenario 6: stale index serves the new title on request",
            session,
        )
        .await;
        let on_disk = fs::read_to_string(&index_file).unwrap_or_default();
        assert!(
            on_disk.contains("V5-LAZY-TITLE-A"),
            "scenario 6: the request-time render must write through to {} — \
             got:\n{on_disk}\n{}",
            index_file.display(),
            session.logs(),
        );

        // --------------------------------------------------------------
        // Scenario 7 (#1027 c) — feed-style non-HTML route, same tick:
        // /feed.xml lists titles, so the frontmatter edit above also
        // staled it. No browser tab ever subscribes for a feed — the
        // request-time render is its ONLY refresh path.
        // --------------------------------------------------------------
        let feed_file = html_root.join("feed.xml");
        assert_file_lacks(
            &feed_file,
            "V5-LAZY-TITLE-A",
            "scenario 7: feed file must stay stale until requested",
            session,
        );
        poll_until_contains(
            client,
            &format!("{base}/feed.xml"),
            "V5-LAZY-TITLE-A",
            SCENARIO_DEADLINE,
            "scenario 7: stale feed serves the new title on request",
            session,
        )
        .await;
        let feed_resp = client
            .get(format!("{base}/feed.xml"))
            .send()
            .await
            .expect("GET /feed.xml for content-type check");
        let ct = feed_resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert!(
            ct.starts_with("application/xml"),
            "request-rendered feed must keep its non-HTML Content-Type, got {ct:?}"
        );
        let feed_body = feed_resp.text().await.unwrap_or_default();
        assert!(
            feed_body.contains("V5-LAZY-TITLE-A"),
            "feed body must carry the new title after the request-time render; \
             got:\n{feed_body}"
        );
        assert!(
            !feed_body.contains("<script"),
            "non-HTML output must not get the livereload script injected; \
             got:\n{feed_body}"
        );
        let feed_on_disk = fs::read_to_string(&feed_file).unwrap_or_default();
        assert!(
            feed_on_disk.contains("V5-LAZY-TITLE-A"),
            "scenario 7: the request-time render must write through to {} — \
             got:\n{feed_on_disk}",
            feed_file.display(),
        );
    }

    // ------------------------------------------------------------------
    // Scenario 8 (#1027 f) — deleted content file: its route 404s and
    // is NOT lazily resurrected. Create a doomed post (watch-ADD
    // discovery materialises the route; the first GET lazily renders
    // it), then delete the file: the route table swap drops the route,
    // the vanish diff prunes its HTML, and later requests must keep
    // 404ing — a reverse-lookup miss, never a resurrection render.
    // ------------------------------------------------------------------
    {
        let doomed_src = session.root.join("content/posts/doomed.md");
        let doomed_out = html_root.join("posts/doomed/index.html");
        fs::write(
            &doomed_src,
            "---\ntitle: DOOMED-TITLE-1\ndate: 2026-01-03\n---\n\nDOOMED-MARKER-1 body.\n",
        )
        .expect("create doomed.md");
        poll_until_contains(
            client,
            &format!("{base}/posts/doomed/"),
            "DOOMED-MARKER-1",
            SCENARIO_DEADLINE,
            "scenario 8: created post route materialises and serves on request",
            session,
        )
        .await;

        let sse = subscribe_sse(base).await;
        fs::remove_file(&doomed_src).expect("delete doomed.md");
        // The deletion tick stales the listing routes (index/feed lose
        // the doomed entry), so the SSE `page` gate fires via
        // pages_stale even though nothing was written eagerly.
        let ev = next_sse_event_name(sse, SSE_DEADLINE)
            .await
            .expect("read SSE stream after content deletion");
        assert_eq!(
            ev.as_deref(),
            Some("page"),
            "deleting a content file must broadcast an SSE `page` event so \
             open listings reload (#1027).\n{}",
            session.logs(),
        );
        poll_until_status(
            client,
            &format!("{base}/posts/doomed/"),
            404,
            SCENARIO_DEADLINE,
            "scenario 8: deleted post route 404s",
            session,
        )
        .await;
        // NOT lazily resurrected: repeated requests stay 404 and no
        // request re-materialises the pruned file on disk.
        for attempt in 0..3 {
            let resp = client
                .get(format!("{base}/posts/doomed/"))
                .send()
                .await
                .expect("GET deleted route");
            assert_eq!(
                resp.status().as_u16(),
                404,
                "deleted route must stay 404 (attempt {attempt}) — a 200 here \
                 means the lazy path resurrected a vanished route.\n{}",
                session.logs(),
            );
        }
        assert!(
            !doomed_out.exists(),
            "scenario 8: pruned output {} must not be re-created by requests \
             against the deleted route.\n{}",
            doomed_out.display(),
            session.logs(),
        );
        // The stale listing drops the doomed entry on its next request.
        poll_until_contains(
            client,
            &format!("{base}/"),
            "V5-LAZY-TITLE-A",
            SCENARIO_DEADLINE,
            "scenario 8: index still serves after the deletion tick",
            session,
        )
        .await;
        let index_body = client
            .get(format!("{base}/"))
            .send()
            .await
            .expect("GET / after deletion")
            .text()
            .await
            .unwrap_or_default();
        assert!(
            !index_body.contains("DOOMED-TITLE-1"),
            "index listing must drop the deleted post after its lazy \
             re-render; got:\n{index_body}"
        );
    }

    // ------------------------------------------------------------------
    // Scenario 9 (#1027 g) — HEAD refreshes a stale route: a HEAD
    // request runs the same render-on-request hook as GET (the
    // GET/HEAD-gated leg in serve_page), so it must refresh the stale
    // file on disk while its own response carries no body.
    // ------------------------------------------------------------------
    {
        let a_file = html_root.join("posts/a/index.html");
        let sse = subscribe_sse(base).await;
        fs::write(
            session.root.join("components/shared-note.tsx"),
            "export function SharedNote() {\n  \
             return <p data-testid=\"shared-note\">SHARED-MARKER-V8</p>;\n}\n",
        )
        .expect("edit shared component (HEAD scenario)");
        let ev = next_sse_event_name(sse, SSE_DEADLINE)
            .await
            .expect("read SSE stream after component edit (HEAD scenario)");
        assert_eq!(
            ev.as_deref(),
            Some("page"),
            "the component edit must broadcast an SSE `page` event.\n{}",
            session.logs(),
        );
        assert_file_lacks(
            &a_file,
            "SHARED-MARKER-V8",
            "scenario 9: /posts/a/ must stay stale until the HEAD request",
            session,
        );
        // HEAD-poll: each iteration issues a HEAD (the lazy trigger) and
        // checks the DISK for the refresh — never a GET, so the GET
        // below really is the first GET after the HEAD-triggered render.
        let start = Instant::now();
        loop {
            let resp = client
                .head(format!("{base}/posts/a/"))
                .send()
                .await
                .expect("HEAD /posts/a/");
            assert_eq!(
                resp.status().as_u16(),
                200,
                "HEAD on an existing route must answer 200.\n{}",
                session.logs(),
            );
            let head_body = resp.text().await.unwrap_or_default();
            assert!(
                head_body.is_empty(),
                "a HEAD response must carry no body; got {} bytes:\n{head_body}",
                head_body.len(),
            );
            if fs::read_to_string(&a_file)
                .map(|s| s.contains("SHARED-MARKER-V8"))
                .unwrap_or(false)
            {
                break;
            }
            assert!(
                start.elapsed() < SCENARIO_DEADLINE,
                "scenario 9: HEAD requests did not refresh the stale file {} \
                 within {}s.\nCurrent content: {:?}\n{}",
                a_file.display(),
                SCENARIO_DEADLINE.as_secs(),
                fs::read_to_string(&a_file).unwrap_or_default(),
                session.logs(),
            );
            tokio::time::sleep(POLL_INTERVAL).await;
        }
        // The subsequent (first) GET serves the refreshed bytes.
        let resp = client
            .get(format!("{base}/posts/a/"))
            .send()
            .await
            .expect("GET /posts/a/ after HEAD refresh");
        assert_eq!(resp.status().as_u16(), 200);
        let body = resp.text().await.unwrap_or_default();
        assert!(
            body.contains("SHARED-MARKER-V8"),
            "scenario 9: the GET after a HEAD-triggered refresh must serve the \
             fresh marker; got:\n{body}\n{}",
            session.logs(),
        );
    }

    // ------------------------------------------------------------------
    // Scenario 10 (#1027 e) — closing negative guard, single-shot: the
    // never-edited post's FIRST request after the scenario-9 tick must
    // serve 200 with its original body PLUS the latest shared marker
    // (fresh-on-first-request for the stale sibling), and no foreign
    // markers. Single-shot is safe: scenario 9's HEAD loop proved the
    // tick's stale marks are committed (the refresh happened), so
    // /posts/b/'s staleness is already observable.
    // ------------------------------------------------------------------
    {
        let resp = client
            .get(format!("{base}/posts/b/"))
            .send()
            .await
            .expect("GET /posts/b/ for closing negative guard");
        assert_eq!(
            resp.status().as_u16(),
            200,
            "untouched route /posts/b/ must answer 200"
        );
        let body = resp.text().await.unwrap_or_default();
        assert!(
            body.contains("V1-MARKER-B"),
            "untouched route /posts/b/ must keep its original body marker; \
             got:\n{body}\n{}",
            session.logs(),
        );
        assert!(
            body.contains("SHARED-MARKER-V8"),
            "the FIRST request to the stale sibling must already serve the \
             latest shared-component marker (lazy fresh-on-first-request); \
             got:\n{body}\n{}",
            session.logs(),
        );
        assert!(
            !body.contains("V2-MARKER-A"),
            "/posts/b/ must not contain a.md's body marker (cross-route bleed); \
             got:\n{body}",
        );
        assert!(
            !body.contains("DOOMED-MARKER-1"),
            "/posts/b/ must not contain the deleted post's marker; got:\n{body}",
        );
    }
}

// ---------------------------------------------------------------------------
// Lifecycle and tick-shape regressions from the v9.1 defect sweep (#5107).
// ---------------------------------------------------------------------------

/// Overall watchdog for each short test below.
const OVERALL_DEADLINE_SHORT: Duration = Duration::from_secs(200);

/// Byte length of the captured stderr, used to slice the log at a point in
/// time so an assertion only sees what one action produced.
fn stderr_len(session: &DevSession) -> usize {
    read_log(&session.stderr_path).len()
}

fn stderr_since(session: &DevSession, offset: usize) -> String {
    read_log(&session.stderr_path)
        .get(offset..)
        .unwrap_or_default()
        .to_string()
}

/// Poll the captured stderr (from `offset`) until it contains `needle`.
async fn poll_stderr_contains(
    session: &DevSession,
    offset: usize,
    needle: &str,
    deadline: Duration,
    phase: &str,
) -> String {
    let start = Instant::now();
    loop {
        let tail = stderr_since(session, offset);
        if tail.contains(needle) {
            return tail;
        }
        assert!(
            start.elapsed() < deadline,
            "[{phase}] stderr never contained {needle:?} within {}s.\n{}",
            deadline.as_secs(),
            session.logs(),
        );
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// Wait (under `ZFB_DEV_TIMING=1`) for a tick whose kinds name `file` to
/// finish writing pages, and return the stderr since `offset`. The served
/// bytes cannot signal the tick: a static `"dev"` content document is read
/// at request time, so the edit can be served before its tick runs.
async fn wait_for_tick_on(session: &DevSession, offset: usize, file: &str, phase: &str) -> String {
    let start = Instant::now();
    loop {
        let tail = stderr_since(session, offset);
        if let Some(at) = tail
            .lines()
            .position(|l| l.contains("tick(): kinds=") && l.contains(file))
        {
            if tail
                .lines()
                .skip(at)
                .any(|l| l.contains("tick: page write complete"))
            {
                return tail;
            }
        }
        assert!(
            start.elapsed() < SCENARIO_DEADLINE,
            "[{phase}] no completed tick naming {file:?} within {}s.\n\
             --- stderr since the edit ---\n{tail}\n{}",
            SCENARIO_DEADLINE.as_secs(),
            session.logs(),
        );
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// #5272: the handshake's warmup files keep ticking after its first SSE
/// event, and a page request served while a warmup refresh evaluates
/// `paths()` marks that route table as reading bodies. Wait until the tick
/// naming the last warmup file has finished (its stale drain runs after the
/// route refresh; a lazy tick writes no page) before the test's own edits
/// and requests.
async fn wait_for_warmup_ticks(session: &DevSession) {
    let last = fs::read_dir(session.root.join("content/posts"))
        .expect("read content/posts")
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let index = name.strip_prefix("__warmup-")?.strip_suffix(".md")?;
            index.parse::<u32>().ok()
        })
        .max()
        .expect("the handshake wrote at least one warmup file");
    let file = format!("__warmup-{last}.md:");
    let start = Instant::now();
    loop {
        let log = stderr_since(session, 0);
        let mut lines = log.lines();
        if lines.any(|l| l.contains("tick(): kinds=") && l.contains(&file))
            && lines.any(|l| l.contains("stale probe: drained"))
        {
            return;
        }
        assert!(
            start.elapsed() < SCENARIO_DEADLINE,
            "[warmup settled] no finished tick naming {file:?} within {}s.\n{}",
            SCENARIO_DEADLINE.as_secs(),
            session.logs(),
        );
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// Entries of `dir` whose names start with `zfb-` (the prefix of every
/// temp directory `zfb dev` creates: shadow sessions, plugin hosts,
/// package-route staging).
fn zfb_temp_entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with("zfb-"))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// Issue #5111: SIGTERM (what process managers, `docker stop` and `kill`
/// send) must shut `zfb dev` down like Ctrl+C — a clean exit and no temp
/// directory left behind. The child gets a private `TMPDIR` so every temp
/// entry it creates is attributable to this process.
#[tokio::test(flavor = "multi_thread")]
async fn dev_e2e_sigterm_exits_cleanly_and_removes_temp_dirs() {
    let _e2e_lock = CrossBinaryE2eLock::acquire();
    let _serial = SERIAL.lock().await;

    let tmp = tempfile::tempdir().expect("create tempdir for dev-loop-basic fixture");
    let proc_tmp = tempfile::tempdir().expect("create private TMPDIR for zfb dev");
    let proc_tmp_path = proc_tmp.path().canonicalize().unwrap();
    let mut session = spawn_dev(
        &tmp,
        &[("TMPDIR", proc_tmp_path.to_str().expect("utf-8 TMPDIR"))],
    );
    let pgid = session.guard.pgid;

    let body = async {
        if boot_and_handshake(&mut session).await.is_none() {
            return ScenarioOutcome::Skipped;
        }
        let before = zfb_temp_entries(&proc_tmp_path);
        // SIGTERM to the dev process only (not the group): the process must
        // handle it itself.
        unsafe {
            libc::kill(pgid, libc::SIGTERM);
        }
        let start = Instant::now();
        let status = loop {
            if let Some(status) = session.guard.try_exit_status() {
                break status;
            }
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "`zfb dev` did not exit within 60s of SIGTERM.\n{}",
                session.logs(),
            );
            tokio::time::sleep(POLL_INTERVAL).await;
        };
        assert!(
            status.success(),
            "`zfb dev` must exit 0 on SIGTERM like on Ctrl+C; got {status:?} \
             (temp entries while running: {before:?}).\n{}",
            session.logs(),
        );
        let after = zfb_temp_entries(&proc_tmp_path);
        assert!(
            after.is_empty(),
            "`zfb dev` left temp entries after SIGTERM: {after:?} \
             (while running: {before:?}).\n{}",
            session.logs(),
        );
        ScenarioOutcome::Completed
    };
    match tokio::time::timeout(OVERALL_DEADLINE_SHORT, body).await {
        Ok(_) => {}
        Err(_) => panic!(
            "[watchdog] SIGTERM test did not finish within {}s.\n{}",
            OVERALL_DEADLINE_SHORT.as_secs(),
            session.logs(),
        ),
    }
}

/// Issue #5112: most `zfb.config` settings are fixed for the dev session
/// (only CSS engine settings are live). Editing one while dev runs must say
/// so — naming the field and telling the user to restart — instead of
/// silently changing nothing.
#[tokio::test(flavor = "multi_thread")]
async fn dev_e2e_boot_identity_config_edit_warns_to_restart() {
    let _e2e_lock = CrossBinaryE2eLock::acquire();
    let _serial = SERIAL.lock().await;

    let tmp = tempfile::tempdir().expect("create tempdir for dev-loop-basic fixture");
    let mut session = spawn_dev(&tmp, &[]);
    let body = async {
        let Some((base, client)) = boot_and_handshake(&mut session).await else {
            return ScenarioOutcome::Skipped;
        };
        let offset = stderr_len(&session);
        fs::write(
            session.root.join("zfb.config.json"),
            r#"{
  "base": "/sub/",
  "collections": [
    {
      "name": "posts",
      "path": "content/posts"
    }
  ]
}
"#,
        )
        .expect("edit zfb.config.json");
        let tail = poll_stderr_contains(
            &session,
            offset,
            "restart `zfb dev`",
            SCENARIO_DEADLINE,
            "config edit warning",
        )
        .await;
        let line = tail
            .lines()
            .find(|l| l.contains("restart `zfb dev`"))
            .unwrap_or_default()
            .to_string();
        assert!(
            line.contains("base"),
            "the restart warning must name the changed field `base`; got {line:?}.\n{}",
            session.logs(),
        );
        // The running session keeps its boot identity: still served at `/`.
        let resp = client.get(format!("{base}/")).send().await.expect("GET /");
        assert_eq!(resp.status().as_u16(), 200, "{}", session.logs());
        ScenarioOutcome::Completed
    };
    match tokio::time::timeout(OVERALL_DEADLINE_SHORT, body).await {
        Ok(_) => {}
        Err(_) => panic!(
            "[watchdog] config warning test did not finish within {}s.\n{}",
            OVERALL_DEADLINE_SHORT.as_secs(),
            session.logs(),
        ),
    }
}

/// BSD `sed -i` requires a backup suffix (`-i ''`). GNU `sed -i` takes none;
/// a separate empty argument would be read as the script.
fn sed_inplace(path: &Path, from: &str, to: &str) {
    let script = format!("s/{from}/{to}/");
    let mut cmd = Command::new("sed");
    if cfg!(target_os = "macos") {
        cmd.args(["-i", "", &script]);
    } else {
        cmd.args(["-i", &script]);
    }
    let status = cmd.arg(path).status().expect("spawn sed");
    assert!(status.success(), "sed -i exited {status}");
}

/// Issue #5113 / #5142: an atomic save (write a sibling temp file, rename
/// it over the entry, or `sed -i`) of an existing content entry must take
/// the same content fast path as an in-place edit, not the create/remove
/// discovery path for the vanished temp file.
#[tokio::test(flavor = "multi_thread")]
async fn dev_e2e_atomic_save_keeps_content_fast_path() {
    let _e2e_lock = CrossBinaryE2eLock::acquire();
    let _serial = SERIAL.lock().await;

    let tmp = tempfile::tempdir().expect("create tempdir for dev-loop-basic fixture");
    let mut session = spawn_dev(&tmp, &[("ZFB_DEV_TIMING", "1")]);
    let body = async {
        let Some((base, client)) = boot_and_handshake(&mut session).await else {
            return ScenarioOutcome::Skipped;
        };
        wait_for_warmup_ticks(&session).await;
        let entry = session.root.join("content/posts/a.md");
        let doc = |marker: &str| {
            format!(
                "---\ntitle: Alpha\ndate: 2026-01-01\n---\n\n{marker} body for the alpha post.\n"
            )
        };

        // Control: an in-place edit takes the fast path.
        let offset = stderr_len(&session);
        fs::write(&entry, doc("INPLACE-5113-MARKER")).expect("in-place edit");
        poll_until_contains(
            &client,
            &format!("{base}/posts/a/"),
            "INPLACE-5113-MARKER",
            SCENARIO_DEADLINE,
            "atomic save: in-place control edit served",
            &session,
        )
        .await;
        let control = wait_for_tick_on(&session, offset, "a.md:", "in-place control").await;
        assert!(
            control.contains("content-fast-path: rebundle=skipped"),
            "control: an in-place body edit must take the content fast path.\n{}",
            session.logs(),
        );

        // Atomic save of the same file.
        let offset = stderr_len(&session);
        let temp = session.root.join("content/posts/a.md.tmp~");
        fs::write(&temp, doc("ATOMIC-5113-MARKER")).expect("write temp file");
        fs::rename(&temp, &entry).expect("rename temp over entry");
        poll_until_contains(
            &client,
            &format!("{base}/posts/a/"),
            "ATOMIC-5113-MARKER",
            SCENARIO_DEADLINE,
            "atomic save: edit served",
            &session,
        )
        .await;
        let tail = wait_for_tick_on(&session, offset, "a.md:", "atomic save").await;
        assert!(
            !tail
                .lines()
                .any(|l| l.contains("discovery:") && l.contains("tmp~")),
            "the vanished temp file must not reach the tick as a created/removed source.\n\
             --- stderr since the atomic save ---\n{tail}\n{}",
            session.logs(),
        );
        assert!(
            tail.contains("content-fast-path: rebundle=skipped"),
            "an atomic save must take the content fast path like the in-place edit.\n\
             --- stderr since the atomic save ---\n{tail}\n{}",
            session.logs(),
        );

        // Real `sed -i`. BSD sed (macOS) writes `.!<pid>!<filename>` and
        // keeps the `.md` extension; GNU sed writes `sedXXXXXX`.
        let offset = stderr_len(&session);
        sed_inplace(&entry, "ATOMIC-5113-MARKER", "SED-5113-MARKER");
        poll_until_contains(
            &client,
            &format!("{base}/posts/a/"),
            "SED-5113-MARKER",
            SCENARIO_DEADLINE,
            "sed -i edit served",
            &session,
        )
        .await;
        let tail = wait_for_tick_on(&session, offset, "a.md:", "sed -i").await;
        assert!(
            !tail.lines().any(|line| line.contains("discovery:")),
            "sed -i must not take the discovery path for its vanished temp file.\n\
             --- stderr since sed -i ---\n{tail}\n{}",
            session.logs(),
        );
        assert!(
            tail.contains("content-fast-path: rebundle=skipped"),
            "sed -i must take the content fast path like the in-place edit.\n\
             --- stderr since sed -i ---\n{tail}\n{}",
            session.logs(),
        );
        ScenarioOutcome::Completed
    };
    match tokio::time::timeout(OVERALL_DEADLINE_SHORT, body).await {
        Ok(_) => {}
        Err(_) => panic!(
            "[watchdog] atomic save test did not finish within {}s.\n{}",
            OVERALL_DEADLINE_SHORT.as_secs(),
            session.logs(),
        ),
    }
}

// ---------------------------------------------------------------------------
// R4 (#5279): folders that are replaced or appear after `zfb dev` started.
// zfb 10.1.0 watched each source folder once: after `pages/` was removed and
// recreated (a `git switch`), an edit was never seen and the old page stayed;
// a collection folder created after start was never watched. Each test edits
// once and polls the served page.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn dev_e2e_recreated_pages_folder_is_watched_again() {
    let _e2e_lock = CrossBinaryE2eLock::acquire();
    let _serial = SERIAL.lock().await;

    let tmp = tempfile::tempdir().expect("create tempdir");
    let mut session = spawn_dev_with_setup(&tmp, &[], |root| {
        write_marker_page(&root.join("pages/r4.tsx"), "R4-FIRST-MARKER", false);
        write_marker_page(&root.join("pages/r4-gone.tsx"), "R4-GONE-MARKER", false);
    });
    let body = async {
        let Some((base, client)) = boot_and_handshake(&mut session).await else {
            return;
        };
        let url = format!("{base}/r4");
        poll_until_contains(
            &client,
            &url,
            "R4-FIRST-MARKER",
            SCENARIO_DEADLINE,
            "boot",
            &session,
        )
        .await;
        let gone_url = format!("{base}/r4-gone");
        poll_until_contains(
            &client,
            &gone_url,
            "R4-GONE-MARKER",
            SCENARIO_DEADLINE,
            "boot (page the switch removes)",
            &session,
        )
        .await;

        // Replace pages/ with a folder that lacks one page, as a branch
        // switch does, then edit one page once. Renaming the folder sends no
        // per-file removal, so the missing page must still go away.
        let pages = session.root.join("pages");
        let away = session.root.join("pages-before-switch");
        fs::rename(&pages, &away).expect("move pages away");
        copy_dir(&away, &pages).expect("recreate pages");
        fs::remove_file(pages.join("r4-gone.tsx")).expect("drop one page from the new pages/");
        write_marker_page(&pages.join("r4.tsx"), "R4-SECOND-MARKER", false);

        poll_until_contains(
            &client,
            &url,
            "R4-SECOND-MARKER",
            SCENARIO_DEADLINE,
            "edit after pages/ was recreated",
            &session,
        )
        .await;
        poll_until_status(
            &client,
            &gone_url,
            404,
            SCENARIO_DEADLINE,
            "page missing from the recreated pages/",
            &session,
        )
        .await;
    };
    if tokio::time::timeout(OVERALL_DEADLINE_SHORT, body)
        .await
        .is_err()
    {
        panic!(
            "[watchdog] recreated pages/ test did not finish within {}s.\n{}",
            OVERALL_DEADLINE_SHORT.as_secs(),
            session.logs(),
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn dev_e2e_collection_folder_created_after_start_is_watched() {
    let _e2e_lock = CrossBinaryE2eLock::acquire();
    let _serial = SERIAL.lock().await;

    let tmp = tempfile::tempdir().expect("create tempdir");
    // A second collection whose folder does not exist yet; the fixture's
    // own `content/posts` stays for the watcher handshake.
    let mut session = spawn_dev_with_setup(&tmp, &[], |root| {
        fs::write(
            root.join("zfb.config.json"),
            r#"{"collections":[{"name":"posts","path":"content/posts"},{"name":"notes","path":"notes/all"}]}"#,
        )
        .expect("write config");
        fs::write(
            root.join("pages/notes-list.tsx"),
            "import type { StaticPropsContext } from \"@takazudo/zfb/content\";\n\
             export async function getStaticProps({ content }: StaticPropsContext) {\n\
             \x20 const notes = await content.list<\"notes\", { title: string }>(\"notes\");\n\
             \x20 return { props: { titles: notes.map((n) => n.data.title) } };\n\
             }\n\
             export default function Page({ titles }: { titles: string[] }) {\n\
             \x20 return <html><body><ul>{titles.map((t) => <li>{t}</li>)}</ul></body></html>;\n\
             }\n",
        )
        .expect("write notes list page");
    });
    let body = async {
        let Some((base, client)) = boot_and_handshake(&mut session).await else {
            return;
        };
        let notes = session.root.join("notes/all");
        fs::create_dir_all(&notes).expect("create notes/all");
        fs::write(
            notes.join("late.md"),
            "---\ntitle: R4 Late Note Marker\n---\n\nbody\n",
        )
        .expect("write late note");

        poll_until_contains(
            &client,
            &format!("{base}/notes-list"),
            "R4 Late Note Marker",
            SCENARIO_DEADLINE,
            "entry in a collection folder created after start",
            &session,
        )
        .await;
    };
    if tokio::time::timeout(OVERALL_DEADLINE_SHORT, body)
        .await
        .is_err()
    {
        panic!(
            "[watchdog] late collection folder test did not finish within {}s.\n{}",
            OVERALL_DEADLINE_SHORT.as_secs(),
            session.logs(),
        );
    }
}

/// #5279: a symlinked entry is followed since rob-3 (zfb 10.1.0 skipped
/// it); an edit to the link's target outside the watched folders must
/// reach the page.
#[tokio::test(flavor = "multi_thread")]
async fn dev_e2e_edit_to_a_symlink_target_is_served() {
    let _e2e_lock = CrossBinaryE2eLock::acquire();
    let _serial = SERIAL.lock().await;

    let tmp = tempfile::tempdir().expect("create tempdir");
    let mut session = spawn_dev_with_setup(&tmp, &[], |root| {
        fs::create_dir_all(root.join("drafts")).expect("create drafts/");
        fs::write(
            root.join("drafts/linked.md"),
            "---\ntitle: R4 Link First Marker\n---\n\nbody\n",
        )
        .expect("write link target");
        std::os::unix::fs::symlink(
            "../../drafts/linked.md",
            root.join("content/posts/linked.md"),
        )
        .expect("create symlinked entry");
    });
    let body = async {
        let Some((base, client)) = boot_and_handshake(&mut session).await else {
            return;
        };
        let url = format!("{base}/");
        poll_until_contains(
            &client,
            &url,
            "R4 Link First Marker",
            SCENARIO_DEADLINE,
            "boot",
            &session,
        )
        .await;
        fs::write(
            session.root.join("drafts/linked.md"),
            "---\ntitle: R4 Link Second Marker\n---\n\nbody\n",
        )
        .expect("edit link target");
        poll_until_contains(
            &client,
            &url,
            "R4 Link Second Marker",
            SCENARIO_DEADLINE,
            "edit to the link target",
            &session,
        )
        .await;
    };
    if tokio::time::timeout(OVERALL_DEADLINE_SHORT, body)
        .await
        .is_err()
    {
        panic!(
            "[watchdog] symlink target test did not finish within {}s.\n{}",
            OVERALL_DEADLINE_SHORT.as_secs(),
            session.logs(),
        );
    }
}
