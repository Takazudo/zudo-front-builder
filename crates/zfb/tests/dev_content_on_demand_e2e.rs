//! Demand-driven content preparation in `zfb dev` (#4902).
//!
//! `zfb dev` serves snapshot collections through the native host's `"dev"`
//! content source: the SSR bundle carries only executable content modules,
//! and each request prepares exactly the documents it reads. A tick of
//! in-place edits to static documents whose metadata is unchanged skips the
//! SSR rebundle.
//!
//! One real `zfb dev --port 0` session (Cold boot, so nothing renders
//! eagerly) over `tests/fixtures/dev-content-on-demand/` asserts structural
//! counters, never timings. `ZFB_DEV_TIMING=1` makes the binary print:
//!
//! - `[zfb-timing] ssr-bundle: start` once per SSR bundle;
//! - `[zfb-timing] content-prepare: source=dev entry=<collection>/<id> ...`
//!   once per host document compilation (a prepared-cache miss);
//! - `[zfb-timing] content-fast-path: rebundle=skipped|required ...` for each
//!   content-only tick.
//!
//! Scenarios, in order:
//!
//! 1. requesting `/docs/a` prepares only `docs/a`;
//! 2. an executable MDX document renders through its bundled module, and
//!    each `content-prepare` line ends with the representation the document
//!    took (`representation=static` for `a`, `executable` for `c`; #4986);
//! 3. a body-only edit of `a` is served fresh with zero SSR bundles and
//!    `docs/b` still unprepared;
//!    An edit of `d`, which `pages/direct.tsx` imports as a module, is
//!    refused by the fast path ("imported by a bundled module") and
//!    rebundles (scenario 3b);
//! 4. a shared component edit rebundles, `a` and later `b` show the new
//!    component, and `b` is prepared only when requested;
//! 5. a frontmatter edit of `b` takes the rebundle path and is served;
//! 6. invalid frontmatter keeps serving the last good document with a
//!    diagnostic, and the correction recovers.
//!
//! The session runs with `ZFB_DEV_CONTENT_RETAINED=1` so every request and
//! tick works against the smallest generation table. The `revision-retired`
//! and re-open codes themselves are pinned by `runtime_content`'s unit tests,
//! which a single-request-at-a-time HTTP client cannot reach.
//!
//! The #4985 tests each run their own session and hold one tick's native
//! SSR bundle with `ZFB_DEV_TEST_NATIVE_BUNDLE_GATE`. While it is held, a
//! page that renders on request and a page already fresh must answer
//! before the gate is released: a removal, a creation, and a removal with
//! an addition queued behind it (pages in both revisions never answer
//! 404/5xx). After the release, the removed route stops being served and
//! the `/docs` listing follows the change.
//!
//! The #4991 tests hold an **edit** tick's bundle the same way: a
//! frontmatter edit, a page edit, a shared component edit and a page edit
//! whose bundle fails. The edit tick bundles before it takes the pipeline's
//! tick/request exclusion, so a render-on-request page must answer, from the
//! previous revision, while the gate is held. After the release the tick has
//! published exactly one bundle, the edit is served, and a page rendered
//! during the hold is rendered again by the new host; after a failed bundle
//! the previous revision keeps serving and the next good save recovers.
//!
//! The #4993 test adds a broken client script so ticks fail at the
//! client-script pass, deletes a document while it is broken, then removes
//! the script: the listing must drop the deleted title and the deleted page
//! must answer 404. The failed removal tick's page selection reaches the
//! fixing tick only as a carry.
//!
//! The #5002 test keeps that broken client script while it creates a
//! static and an executable document: neither creation tick may print an
//! `ssr-bundle: start` or drop an unadopted preparation, and once the
//! script is removed both documents and the listing are served.
//!
//! The #4994 test re-creates a removed document while the removal tick's
//! bundle is held, so it lands after the bundle's content reads and before
//! the discovery refresh's membership walk. Its `Created` event becomes an
//! edit; the content fast path must still refuse it against the committed
//! baseline and rebundle, so the document's route and the listing serve it.
//!
//! Spawns `zfb dev`: flock-adopting, registered in nextest's
//! `e2e-heavy-locked` group. Not `#[ignore]`d.

#![cfg(unix)]

use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use zfb_test_utils::{zfb_binary, CrossBinaryE2eLock};

const BOOT_DEADLINE: Duration = Duration::from_secs(90);
const SCENARIO_DEADLINE: Duration = Duration::from_secs(60);
const POLL_INTERVAL: Duration = Duration::from_millis(100);
const WARMUP_REWRITE: Duration = Duration::from_millis(1000);
const SKIPPED: &str = "content-fast-path: rebundle=skipped";
const METADATA_REASON: &str =
    "content-fast-path: rebundle=required reason=collection metadata changed";
const REFRESH_FAILED_REASON: &str =
    "content-fast-path: rebundle=required reason=content refresh failed";
const BUNDLE_START: &str = "[zfb-timing] ssr-bundle: start";
const FAST_PATH_DECISION: &str = "content-fast-path: rebundle=";
const IMPORTED_REASON: &str = "is imported by a bundled module";
const BODY_EDIT_ATTEMPTS: usize = 5;

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("dev-content-on-demand")
}

fn copy_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let target = dst.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

struct Dev {
    child: std::process::Child,
    stdout: PathBuf,
    stderr: PathBuf,
}

impl Drop for Dev {
    fn drop(&mut self) {
        unsafe { libc::kill(-(self.child.id() as libc::pid_t), libc::SIGKILL) };
        let _ = self.child.wait();
    }
}

impl Dev {
    fn stderr(&self) -> String {
        fs::read_to_string(&self.stderr).unwrap_or_default()
    }

    fn logs(&self) -> String {
        format!(
            "--- stdout ---\n{}\n--- stderr ---\n{}",
            fs::read_to_string(&self.stdout).unwrap_or_default(),
            self.stderr()
        )
    }

    fn bundles(&self) -> usize {
        self.stderr()
            .lines()
            .filter(|l| l.trim() == "[zfb-timing] ssr-bundle: start")
            .count()
    }

    fn compiles_of(&self, entry: &str) -> usize {
        let needle = format!("content-prepare: source=dev entry={entry} ");
        self.stderr()
            .lines()
            .filter(|l| l.contains(&needle))
            .count()
    }

    /// The `representation=` token of each `content-prepare` line for
    /// `entry`, in log order (#4986).
    fn representations_of(&self, entry: &str) -> Vec<String> {
        let needle = format!("content-prepare: source=dev entry={entry} ");
        self.stderr()
            .lines()
            .filter(|l| l.contains(&needle))
            .filter_map(|l| l.split(" representation=").nth(1))
            .map(|rest| rest.trim().to_string())
            .collect()
    }

    fn compiled_entries(&self) -> Vec<String> {
        self.stderr()
            .lines()
            .filter_map(|l| l.split("content-prepare: source=dev entry=").nth(1))
            .filter_map(|rest| rest.split_whitespace().next())
            .map(str::to_string)
            .collect()
    }
}

fn parse_port(log: &str) -> Option<u16> {
    let idx = log.find("http://")?;
    let token = log[idx + "http://".len()..].split_whitespace().next()?;
    let digits: String = token[token.find(':')? + 1..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

async fn get(client: &reqwest::Client, url: &str) -> Option<(u16, String)> {
    let response = client.get(url).send().await.ok()?;
    let status = response.status().as_u16();
    Some((status, response.text().await.ok()?))
}

/// One GET whose request and body both finish by `deadline`. An answer
/// completed after it is reported as an error, never as an answer.
async fn get_by(
    client: &reqwest::Client,
    url: &str,
    deadline: Instant,
) -> Result<(u16, String), String> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err("deadline reached before the request".into());
    }
    let response = client
        .get(url)
        .timeout(remaining)
        .send()
        .await
        .map_err(|e| format!("request error: {e}"))?;
    let status = response.status().as_u16();
    let body = response
        .text()
        .await
        .map_err(|e| format!("{status} body error: {e}"))?;
    if Instant::now() > deadline {
        return Err(format!("{status} answered after the deadline: {body}"));
    }
    Ok((status, body))
}

/// Polls `url` until a 200 answer satisfies `accept`, every attempt bounded
/// by one `SCENARIO_DEADLINE` from the first.
async fn poll_until(
    dev: &Dev,
    client: &reqwest::Client,
    url: &str,
    phase: &str,
    accept: impl Fn(&str) -> bool,
) -> String {
    let deadline = Instant::now() + SCENARIO_DEADLINE;
    let mut last = String::from("(no response)");
    let mut last_error = String::from("(none)");
    while Instant::now() < deadline {
        match get_by(client, url, deadline).await {
            Ok((200, body)) if accept(&body) => return body,
            Ok((status, body)) => last = format!("{status}: {body}"),
            Err(error) => last_error = error,
        }
        tokio::time::sleep(POLL_INTERVAL.min(deadline.saturating_duration_since(Instant::now())))
            .await;
    }
    panic!(
        "{phase}: {url} never matched; last: {last}; last error: {last_error}\n{}",
        dev.logs()
    );
}

/// Polls `url` until an answer satisfies `done`. Every other answer must be
/// a 200 that satisfies `allowed`: a non-200 or any other body fails at
/// once. A request that does not complete is retried within the deadline.
async fn poll_until_only(
    dev: &Dev,
    client: &reqwest::Client,
    url: &str,
    phase: &str,
    done: impl Fn(&str) -> bool,
    allowed: impl Fn(&str) -> bool,
) {
    let deadline = Instant::now() + SCENARIO_DEADLINE;
    let mut last_error = String::from("(none)");
    while Instant::now() < deadline {
        match get_by(client, url, deadline).await {
            Ok((200, body)) if done(&body) => return,
            Ok((200, body)) if allowed(&body) => {}
            Ok((status, body)) => panic!(
                "{phase}: {url} answered outside the contract: {status}: {body}\n{}",
                dev.logs()
            ),
            Err(error) => last_error = error,
        }
        tokio::time::sleep(POLL_INTERVAL.min(deadline.saturating_duration_since(Instant::now())))
            .await;
    }
    panic!(
        "{phase}: {url} never matched; last error: {last_error}\n{}",
        dev.logs()
    );
}

fn log_count(dev: &Dev, needle: &str) -> usize {
    dev.stderr().matches(needle).count()
}

async fn wait_until(dev: &Dev, phase: &str, done: impl Fn() -> bool) {
    let start = Instant::now();
    while start.elapsed() < SCENARIO_DEADLINE {
        if done() {
            return;
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
    panic!("{phase}: condition never held\n{}", dev.logs());
}

/// Waits for an occurrence of `needle` beyond the `before` already logged,
/// so a line from an earlier tick never satisfies a later scenario.
async fn wait_for_new_log(dev: &Dev, phase: &str, needle: &str, before: usize) {
    let start = Instant::now();
    while start.elapsed() < SCENARIO_DEADLINE {
        if log_count(dev, needle) > before {
            return;
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
    panic!(
        "{phase}: expected a new `{needle}` log line\n{}",
        dev.logs()
    );
}

/// One `zfb dev --port 0` Cold-boot session over a fresh copy of the
/// fixture, answered `/` at least once.
struct Session {
    dev: Dev,
    base: String,
    client: reqwest::Client,
    /// Canonical, so watcher event paths (`/private/var/...` on macOS)
    /// compare equal to the paths the tests write.
    root: PathBuf,
    _tmp: tempfile::TempDir,
}

async fn start_session(extra_env: &[(&str, &str)]) -> Session {
    start_configured_session(extra_env, |_| {}).await
}

async fn start_configured_session(
    extra_env: &[(&str, &str)],
    configure: impl FnOnce(&Path),
) -> Session {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap().join("site");
    copy_dir(&fixture_dir(), &root);
    configure(&root);

    let stdout = root.join(".zfb-dev-stdout.log");
    let stderr = root.join(".zfb-dev-stderr.log");
    let mut command = Command::new(zfb_binary!());
    command
        .arg("--verbose")
        .args(["dev", "--port", "0"])
        .current_dir(&root)
        .env("ZFB_DEV_TIMING", "1")
        .env("ZFB_DEV_BOOT_LAZY", "cold")
        .env("ZFB_DEV_CONTENT_RETAINED", "1")
        .env_remove("ZFB_DEV_EAGER")
        .env_remove("ZFB_LAZY_DEV_RENDER")
        .env_remove("ZFB_DEV_DEFER_BUNDLE")
        .env_remove("ZFB_DEV_TEST_NATIVE_BUNDLE_GATE")
        .stdout(Stdio::from(fs::File::create(&stdout).unwrap()))
        .stderr(Stdio::from(fs::File::create(&stderr).unwrap()))
        .process_group(0);
    for (key, value) in extra_env {
        command.env(key, value);
    }
    let mut dev = Dev {
        child: command.spawn().expect("spawn zfb dev"),
        stdout,
        stderr,
    };

    let boot = Instant::now();
    let port = loop {
        if let Some(status) = dev.child.try_wait().unwrap() {
            panic!("zfb dev exited early ({status:?})\n{}", dev.logs());
        }
        if let Some(port) = parse_port(&fs::read_to_string(&dev.stdout).unwrap_or_default()) {
            break port;
        }
        assert!(
            boot.elapsed() < BOOT_DEADLINE,
            "no ready banner\n{}",
            dev.logs()
        );
        tokio::time::sleep(POLL_INTERVAL).await;
    };
    let base = format!("http://localhost:{port}");
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap();
    poll_until(&dev, &client, &format!("{base}/"), "boot", |b| {
        b.contains("home")
    })
    .await;
    Session {
        dev,
        base,
        client,
        root,
        _tmp: tmp,
    }
}

/// Rewrites a dedicated entry until its tick is observed and served, so
/// the watcher is live before a measured change.
async fn warm_up_watcher(dev: &Dev, client: &reqwest::Client, base: &str, docs: &Path) {
    let warmup = docs.join("__warmup.md");
    let start = Instant::now();
    let mut revision = 0;
    while !dev
        .stderr()
        .lines()
        .any(|l| l.contains("tick(): kinds=[__warmup.md:"))
    {
        assert!(
            start.elapsed() < BOOT_DEADLINE,
            "watcher never ticked\n{}",
            dev.logs()
        );
        revision += 1;
        fs::write(
            &warmup,
            format!("---\ntitle: Warmup\n---\n\nWarmup revision {revision}.\n"),
        )
        .unwrap();
        tokio::time::sleep(WARMUP_REWRITE).await;
    }
    poll_until(
        dev,
        client,
        &format!("{base}/docs/__warmup"),
        "warmup served",
        |b| b.contains(&format!("Warmup revision {revision}.")),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn content_bodies_are_prepared_on_demand_without_rebundling() {
    let _lock = CrossBinaryE2eLock::acquire();
    let Session {
        dev,
        base,
        client,
        root,
        _tmp,
    } = start_session(&[]).await;
    let docs = root.join("content/docs");

    // 1. A request prepares exactly its own document.
    let a = poll_until(&dev, &client, &format!("{base}/docs/a"), "first A", |b| {
        b.contains("ALPHA-BODY-1")
    })
    .await;
    assert!(a.contains("BANNER-V1") && a.contains("TITLE:Alpha"), "{a}");
    assert_eq!(
        dev.compiled_entries(),
        vec!["docs/a".to_string()],
        "requesting /docs/a must prepare docs/a only\n{}",
        dev.logs()
    );

    // 2. An executable document renders through its bundled module.
    let c = poll_until(
        &dev,
        &client,
        &format!("{base}/docs/c"),
        "executable C",
        |b| b.contains("COMPUTED-42-VALUE"),
    )
    .await;
    assert!(c.contains("TITLE:Computed"), "{c}");
    assert_eq!(dev.compiles_of("docs/b"), 0, "{}", dev.logs());

    // 2b. Each compilation reports the representation it chose (#4986).
    assert_eq!(
        dev.representations_of("docs/a"),
        vec!["static".to_string()],
        "{}",
        dev.logs()
    );
    assert_eq!(
        dev.representations_of("docs/c"),
        vec!["executable".to_string()],
        "{}",
        dev.logs()
    );

    // The watcher must be live before the measured edits.
    warm_up_watcher(&dev, &client, &base, &docs).await;

    // 3. A body-only edit is served fresh with zero SSR bundles. A platform
    //    watcher may coalesce an in-place write into a non-Modified kind
    //    (macOS FSEvents, #1058), which is not a fast-path tick; such an
    //    attempt is let settle and the edit is repeated. The zero-rebundle
    //    assertion applies to the attempt whose tick took the fast path.
    let mut fast_path_attempt = None;
    for attempt in 1..=BODY_EDIT_ATTEMPTS {
        let bundles_before = dev.bundles();
        let skipped_before = log_count(&dev, SKIPPED);
        let decided_before = log_count(&dev, FAST_PATH_DECISION) + bundles_before;
        let body = format!("ALPHA-BODY-2 attempt {attempt}, a longer body.");
        fs::write(
            docs.join("a.md"),
            format!("---\ntitle: Alpha\n---\n\n{body}\n"),
        )
        .unwrap();
        wait_until(&dev, "body edit decision", || {
            log_count(&dev, FAST_PATH_DECISION) + dev.bundles() > decided_before
        })
        .await;
        let skipped = log_count(&dev, SKIPPED) > skipped_before;
        if skipped {
            assert_eq!(
                dev.bundles(),
                bundles_before,
                "a body-only edit must not rebundle the SSR application\n{}",
                dev.logs()
            );
        }
        let a = poll_until(&dev, &client, &format!("{base}/docs/a"), "edited A", |b| {
            b.contains(&body)
        })
        .await;
        assert!(!a.contains("ALPHA-BODY-1"), "{a}");
        if skipped {
            assert_eq!(dev.bundles(), bundles_before, "{}", dev.logs());
            fast_path_attempt = Some(attempt);
            break;
        }
    }
    assert!(
        fast_path_attempt.is_some(),
        "no body edit took the fast path in {BODY_EDIT_ATTEMPTS} attempts\n{}",
        dev.logs()
    );
    assert_eq!(dev.compiles_of("docs/b"), 0, "{}", dev.logs());

    // 3b. A static entry a page imports as a module is baked into the
    //     bundle, so its edit must rebundle rather than take the fast path.
    poll_until(&dev, &client, &format!("{base}/direct"), "direct", |b| {
        b.contains("DIRECT-BODY-1")
    })
    .await;
    let mut decided = false;
    for attempt in 1..=BODY_EDIT_ATTEMPTS {
        let bundles_before = dev.bundles();
        let decisions_before = log_count(&dev, FAST_PATH_DECISION);
        let skipped_before = log_count(&dev, SKIPPED);
        let imported_before = log_count(&dev, IMPORTED_REASON);
        let body = format!("DIRECT-BODY-2 attempt {attempt}.");
        fs::write(
            docs.join("d.md"),
            format!("---\ntitle: Direct\n---\n\n{body}\n"),
        )
        .unwrap();
        poll_until(
            &dev,
            &client,
            &format!("{base}/direct"),
            "edited direct",
            |b| b.contains(&body),
        )
        .await;
        assert!(dev.bundles() > bundles_before, "{}", dev.logs());
        if log_count(&dev, FAST_PATH_DECISION) > decisions_before {
            assert_eq!(log_count(&dev, SKIPPED), skipped_before, "{}", dev.logs());
            assert!(
                log_count(&dev, IMPORTED_REASON) > imported_before,
                "{}",
                dev.logs()
            );
            decided = true;
            break;
        }
    }
    assert!(
        decided,
        "no edit of the imported entry reached the fast-path decision\n{}",
        dev.logs()
    );

    // 4. A shared component edit rebundles; documents are re-prepared only
    //    when requested.
    let bundles_before = dev.bundles();
    fs::write(
        root.join("components/Banner.tsx"),
        "export function Banner() {\n  return <p class=\"banner\">BANNER-V2-EDITED</p>;\n}\n",
    )
    .unwrap();
    let a = poll_until(
        &dev,
        &client,
        &format!("{base}/docs/a"),
        "component A",
        |b| b.contains("BANNER-V2-EDITED"),
    )
    .await;
    assert!(a.contains("ALPHA-BODY-2"), "{a}");
    assert!(dev.bundles() > bundles_before, "{}", dev.logs());
    assert_eq!(
        dev.compiles_of("docs/b"),
        0,
        "a component edit must not prepare every document eagerly\n{}",
        dev.logs()
    );
    let b = poll_until(
        &dev,
        &client,
        &format!("{base}/docs/b"),
        "component B",
        |b| b.contains("BANNER-V2-EDITED"),
    )
    .await;
    assert!(b.contains("BETA-BODY-1"), "{b}");
    assert!(dev.compiles_of("docs/b") >= 1, "{}", dev.logs());

    // 5. A frontmatter edit changes metadata and takes the rebundle path.
    let bundles_before = dev.bundles();
    let metadata_before = log_count(&dev, METADATA_REASON);
    fs::write(
        docs.join("b.md"),
        "---\ntitle: Beta Renamed\n---\n\nBETA-BODY-1 untouched body.\n",
    )
    .unwrap();
    poll_until(
        &dev,
        &client,
        &format!("{base}/docs/b"),
        "retitled B",
        |b| b.contains("TITLE:Beta Renamed"),
    )
    .await;
    wait_for_new_log(&dev, "metadata reason", METADATA_REASON, metadata_before).await;
    // The host serves fresh metadata on its own, so the title can appear
    // before the rebundle this tick schedules; wait for that bundle.
    wait_for_new_log(&dev, "metadata rebundle", BUNDLE_START, bundles_before).await;

    // 6. Invalid frontmatter keeps the last good document; a correction
    //    recovers.
    let refresh_failed_before = log_count(&dev, REFRESH_FAILED_REASON);
    fs::write(
        docs.join("a.md"),
        "---\ntitle: [unclosed\n---\n\nALPHA-BROKEN never served.\n",
    )
    .unwrap();
    wait_for_new_log(
        &dev,
        "invalid frontmatter diagnostic",
        REFRESH_FAILED_REASON,
        refresh_failed_before,
    )
    .await;
    let (status, a) = get(&client, &format!("{base}/docs/a"))
        .await
        .expect("GET /docs/a after invalid edit");
    assert_eq!(status, 200, "{a}\n{}", dev.logs());
    assert!(
        a.contains("ALPHA-BODY-2") && !a.contains("ALPHA-BROKEN"),
        "the last good document must keep serving\n{a}\n{}",
        dev.logs()
    );
    fs::write(
        docs.join("a.md"),
        "---\ntitle: Alpha\n---\n\nALPHA-BODY-3 recovered after the fix.\n",
    )
    .unwrap();
    poll_until(
        &dev,
        &client,
        &format!("{base}/docs/a"),
        "recovered A",
        |b| b.contains("ALPHA-BODY-3") && b.contains("TITLE:Alpha"),
    )
    .await;
}

// ── #4985: a structural tick keeps answering while its SSR bundle is held ──

const HELD: &str = "native bundle waiting for test release";
const REFRESH_DONE: &str = "[zfb-timing] tick=";

/// Byte offset just past the first `needle` at or after `from`.
async fn wait_for_line(dev: &Dev, from: usize, needle: &str, phase: &str) -> usize {
    let start = Instant::now();
    while start.elapsed() < SCENARIO_DEADLINE {
        let log = dev.stderr();
        if let Some(at) = log.get(from..).and_then(|rest| rest.find(needle)) {
            return from + at + needle.len();
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
    panic!("{phase}: expected `{needle}`\n{}", dev.logs());
}

/// The test seam `ZFB_DEV_TEST_NATIVE_BUNDLE_GATE`: the next watcher intake
/// consisting of `target` alone arms the gate, and that tick's native SSR
/// bundle waits until the gate file is removed.
struct BundleGate {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

impl BundleGate {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("gate outside the watched project");
        let path = dir.path().join("bundle-gate");
        Self { _dir: dir, path }
    }

    fn env(&self) -> (&'static str, &str) {
        (
            "ZFB_DEV_TEST_NATIVE_BUNDLE_GATE",
            self.path.to_str().expect("UTF-8 gate path"),
        )
    }

    fn request(&self, target: &Path) {
        let staged = self.path.with_extension("staged");
        fs::write(&staged, target.to_str().expect("UTF-8 fixture path")).unwrap();
        fs::rename(staged, self.path.with_extension("request")).unwrap();
    }

    fn held(&self) -> bool {
        self.path.exists()
    }

    fn release(&self) {
        fs::remove_file(&self.path).expect("release the held bundle");
    }
}

/// Applies `change` with the gate requested for `target`, waits until that
/// tick's bundle is held, and checks the held tick was for `target` alone.
/// Returns the stderr offset of the held line.
async fn hold_bundle_for(
    dev: &Dev,
    gate: &BundleGate,
    target: &Path,
    change: impl FnOnce(),
) -> usize {
    let start = dev.stderr().len();
    gate.request(target);
    change();
    let held = wait_for_line(dev, start, HELD, "hold the tick's SSR bundle").await;
    let log = dev.stderr();
    let intake = log[start..held]
        .lines()
        .rev()
        .find_map(|l| l.split_once("intake paths: ").map(|(_, p)| p.to_string()))
        .unwrap_or_default();
    assert!(
        intake.starts_with(&format!("{}:", target.display())) && !intake.contains(", "),
        "the held tick must be for {} alone; intake: {intake}\n{}",
        target.display(),
        dev.logs()
    );
    assert!(gate.held(), "{}", dev.logs());
    held
}

/// GETs `url` while the bundle is held. The answer must arrive while the
/// gate file still exists (ordering, not a duration): a request that waits
/// for the tick cannot answer before the test releases it.
async fn get_while_held(
    dev: &Dev,
    client: &reqwest::Client,
    gate: &BundleGate,
    url: &str,
    phase: &str,
    accept: impl Fn(&str) -> bool,
) {
    let answer = get(client, url).await;
    assert!(
        gate.held(),
        "{phase}: the gate was released before {url} answered\n{}",
        dev.logs()
    );
    let Some((status, body)) = answer else {
        panic!(
            "{phase}: {url} got no answer while the tick's bundle was held\n{}",
            dev.logs()
        );
    };
    assert_eq!(status, 200, "{phase}: {url}: {body}\n{}", dev.logs());
    assert!(accept(&body), "{phase}: {url}: {body}\n{}", dev.logs());
}

fn lazy_renders_of(dev: &Dev, url: &str) -> usize {
    log_count(dev, &format!("lazy-render url={url} "))
}

/// GETs a page that has not been rendered since the last structural tick,
/// so it renders on request, and proves it took that path.
async fn get_render_on_request_while_held(
    dev: &Dev,
    client: &reqwest::Client,
    gate: &BundleGate,
    base: &str,
    path: &str,
    phase: &str,
    accept: impl Fn(&str) -> bool,
) {
    let before = lazy_renders_of(dev, path);
    get_while_held(dev, client, gate, &format!("{base}{path}"), phase, accept).await;
    assert!(
        lazy_renders_of(dev, path) > before,
        "{phase}: {path} must render on request\n{}",
        dev.logs()
    );
}

async fn poll_until_gone(dev: &Dev, client: &reqwest::Client, url: &str, phase: &str) {
    let deadline = Instant::now() + SCENARIO_DEADLINE;
    let mut last = String::from("(no response)");
    let mut last_error = String::from("(none)");
    while Instant::now() < deadline {
        match get_by(client, url, deadline).await {
            Ok((404, _)) => return,
            Ok((status, body)) => last = format!("{status}: {body}"),
            Err(error) => last_error = error,
        }
        tokio::time::sleep(POLL_INTERVAL.min(deadline.saturating_duration_since(Instant::now())))
            .await;
    }
    panic!(
        "{phase}: {url} is still served; last: {last}; last error: {last_error}\n{}",
        dev.logs()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removal_keeps_answering_unrelated_requests_while_its_bundle_is_held() {
    let _lock = CrossBinaryE2eLock::acquire();
    let gate = BundleGate::new();
    let Session {
        dev,
        base,
        client,
        root,
        _tmp,
    } = start_session(&[gate.env()]).await;
    let docs = root.join("content/docs");
    warm_up_watcher(&dev, &client, &base, &docs).await;
    poll_until(&dev, &client, &format!("{base}/docs"), "listing", |b| {
        b.contains("LIST:Computed")
    })
    .await;
    poll_until(&dev, &client, &format!("{base}/docs/a"), "fresh A", |b| {
        b.contains("ALPHA-BODY-1")
    })
    .await;

    let removed = docs.join("c.mdx");
    let bundles_before = dev.bundles();
    let held = hold_bundle_for(&dev, &gate, &removed, || fs::remove_file(&removed).unwrap()).await;
    // `/docs/b` has never been rendered, so it renders on request; `/docs/a`
    // was just served and is answered from disk.
    get_render_on_request_while_held(
        &dev,
        &client,
        &gate,
        &base,
        "/docs/b",
        "held removal",
        |b| b.contains("BETA-BODY-1"),
    )
    .await;
    get_while_held(
        &dev,
        &client,
        &gate,
        &format!("{base}/docs/a"),
        "held removal",
        |b| b.contains("ALPHA-BODY-1"),
    )
    .await;
    gate.release();

    wait_for_line(&dev, held, REFRESH_DONE, "removal refresh").await;
    poll_until_gone(&dev, &client, &format!("{base}/docs/c"), "removed C").await;
    poll_until(
        &dev,
        &client,
        &format!("{base}/docs"),
        "listing without C",
        |b| b.contains("LIST:Alpha") && !b.contains("LIST:Computed"),
    )
    .await;
    assert_eq!(
        dev.bundles(),
        bundles_before + 1,
        "the removal tick must publish exactly one SSR bundle\n{}",
        dev.logs()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_creation_keeps_answering_unrelated_requests_while_its_bundle_is_held() {
    let _lock = CrossBinaryE2eLock::acquire();
    let gate = BundleGate::new();
    let Session {
        dev,
        base,
        client,
        root,
        _tmp,
    } = start_session(&[gate.env()]).await;
    let docs = root.join("content/docs");
    warm_up_watcher(&dev, &client, &base, &docs).await;
    poll_until(&dev, &client, &format!("{base}/docs/a"), "fresh A", |b| {
        b.contains("ALPHA-BODY-1")
    })
    .await;

    let created = docs.join("e.md");
    let bundles_before = dev.bundles();
    let held = hold_bundle_for(&dev, &gate, &created, || {
        fs::write(&created, "---\ntitle: Echo\n---\n\nECHO-BODY-1 created.\n").unwrap()
    })
    .await;
    get_render_on_request_while_held(
        &dev,
        &client,
        &gate,
        &base,
        "/docs/b",
        "held creation",
        |b| b.contains("BETA-BODY-1"),
    )
    .await;
    get_while_held(
        &dev,
        &client,
        &gate,
        &format!("{base}/docs/a"),
        "held creation",
        |b| b.contains("ALPHA-BODY-1"),
    )
    .await;
    gate.release();

    wait_for_line(&dev, held, REFRESH_DONE, "creation refresh").await;
    poll_until(&dev, &client, &format!("{base}/docs/e"), "created E", |b| {
        b.contains("ECHO-BODY-1")
    })
    .await;
    poll_until(
        &dev,
        &client,
        &format!("{base}/docs"),
        "listing with E",
        |b| b.contains("LIST:Echo"),
    )
    .await;
    assert_eq!(
        dev.bundles(),
        bundles_before + 1,
        "the creation tick must publish exactly one SSR bundle\n{}",
        dev.logs()
    );
}

/// A removal and an addition back to back (the directory-swap report): the
/// removal's bundle is held while the addition is queued behind it. Pages
/// present in both revisions must never answer 404 or 5xx.
#[tokio::test(flavor = "multi_thread")]
async fn a_removal_then_addition_never_fails_a_page_present_in_both_revisions() {
    let _lock = CrossBinaryE2eLock::acquire();
    let gate = BundleGate::new();
    let Session {
        dev,
        base,
        client,
        root,
        _tmp,
    } = start_session(&[gate.env()]).await;
    let docs = root.join("content/docs");
    warm_up_watcher(&dev, &client, &base, &docs).await;
    poll_until(&dev, &client, &format!("{base}/docs"), "listing", |b| {
        b.contains("LIST:Computed")
    })
    .await;

    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let poller = {
        let stop = std::sync::Arc::clone(&stop);
        let client = client.clone();
        let urls = [format!("{base}/docs/a"), format!("{base}/docs")];
        tokio::spawn(async move {
            let mut failures = Vec::new();
            let mut answers = 0usize;
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                for url in &urls {
                    if let Some((status, _)) = get(&client, url).await {
                        answers += 1;
                        if status == 404 || status >= 500 {
                            failures.push(format!("{url}: {status}"));
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            (answers, failures)
        })
    };

    let removed = docs.join("c.mdx");
    let added = docs.join("e.md");
    let held = hold_bundle_for(&dev, &gate, &removed, || fs::remove_file(&removed).unwrap()).await;
    fs::write(&added, "---\ntitle: Echo\n---\n\nECHO-BODY-1 swapped in.\n").unwrap();
    get_render_on_request_while_held(&dev, &client, &gate, &base, "/docs/b", "held swap", |b| {
        b.contains("BETA-BODY-1")
    })
    .await;
    gate.release();

    wait_for_line(&dev, held, REFRESH_DONE, "swap removal refresh").await;
    poll_until(
        &dev,
        &client,
        &format!("{base}/docs/e"),
        "swapped-in E",
        |b| b.contains("ECHO-BODY-1"),
    )
    .await;
    poll_until(
        &dev,
        &client,
        &format!("{base}/docs"),
        "swapped listing",
        |b| b.contains("LIST:Echo") && !b.contains("LIST:Computed"),
    )
    .await;
    poll_until_gone(&dev, &client, &format!("{base}/docs/c"), "swapped-out C").await;

    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    let (answers, failures) = poller.await.unwrap();
    assert!(answers > 0, "{}", dev.logs());
    assert!(
        failures.is_empty(),
        "a page present in both revisions failed: {failures:?}\n{}",
        dev.logs()
    );
}

// ── #4991: an edit tick keeps answering while its SSR bundle is held ──

const EDIT_PREPARE_FAILED: &str = "[zfb-timing] edit-prepare: done outcome=failed";
const HOME_PAGE_V2: &str = r#"export default function HomePage() {
  return (
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <title>dev-content-on-demand fixture</title>
      </head>
      <body>HOME-V2</body>
    </html>
  );
}
"#;

/// After the held tick is released: the edit tick published exactly one SSR
/// bundle, and `path`, which the edit affects, is rendered again by the new
/// host and shows the new revision — including when the previous host
/// rendered it on request during the hold.
async fn assert_one_bundle_and_a_new_render(
    dev: &Dev,
    client: &reqwest::Client,
    base: &str,
    path: &str,
    bundles_before: usize,
    accept: impl Fn(&str) -> bool,
) {
    let renders_before = lazy_renders_of(dev, path);
    poll_until(
        dev,
        client,
        &format!("{base}{path}"),
        "new revision",
        accept,
    )
    .await;
    assert!(
        lazy_renders_of(dev, path) > renders_before,
        "{path} must be rendered again by the new host after the swap\n{}",
        dev.logs()
    );
    assert_eq!(
        dev.bundles(),
        bundles_before + 1,
        "the edit tick must publish exactly one SSR bundle\n{}",
        dev.logs()
    );
}

/// A frontmatter edit is refused by the content fast path and rebundles
/// (the #4988 probe): the bundle is prepared outside the exclusion.
#[tokio::test(flavor = "multi_thread")]
async fn a_frontmatter_edit_keeps_answering_unrelated_requests_while_its_bundle_is_held() {
    let _lock = CrossBinaryE2eLock::acquire();
    let gate = BundleGate::new();
    let Session {
        dev,
        base,
        client,
        root,
        _tmp,
    } = start_session(&[gate.env()]).await;
    let docs = root.join("content/docs");
    warm_up_watcher(&dev, &client, &base, &docs).await;
    poll_until(&dev, &client, &format!("{base}/docs/b"), "fresh B", |b| {
        b.contains("BETA-BODY-1")
    })
    .await;

    let edited = docs.join("b.md");
    let metadata_before = log_count(&dev, METADATA_REASON);
    let bundles_before = dev.bundles();
    let held = hold_bundle_for(&dev, &gate, &edited, || {
        fs::write(
            &edited,
            "---\ntitle: Beta Renamed\n---\n\nBETA-BODY-1 untouched body.\n",
        )
        .unwrap()
    })
    .await;
    assert!(
        log_count(&dev, METADATA_REASON) > metadata_before,
        "{}",
        dev.logs()
    );
    get_render_on_request_while_held(
        &dev,
        &client,
        &gate,
        &base,
        "/docs/a",
        "held frontmatter edit",
        |b| b.contains("ALPHA-BODY-1"),
    )
    .await;
    // The edited page itself answers from the previous revision.
    get_while_held(
        &dev,
        &client,
        &gate,
        &format!("{base}/docs/b"),
        "held frontmatter edit",
        |b| b.contains("TITLE:Beta<") && !b.contains("Beta Renamed"),
    )
    .await;
    gate.release();
    wait_for_line(&dev, held, REFRESH_DONE, "frontmatter refresh").await;

    poll_until(&dev, &client, &format!("{base}/docs/b"), "renamed B", |b| {
        b.contains("TITLE:Beta Renamed")
    })
    .await;
    assert_one_bundle_and_a_new_render(&dev, &client, &base, "/docs/a", bundles_before, |b| {
        b.contains("ALPHA-BODY-1")
    })
    .await;
    poll_until(
        &dev,
        &client,
        &format!("{base}/docs"),
        "listing follows the rename",
        |b| b.contains("LIST:Beta Renamed"),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_edit_keeps_answering_unrelated_requests_while_its_bundle_is_held() {
    let _lock = CrossBinaryE2eLock::acquire();
    let gate = BundleGate::new();
    let Session {
        dev,
        base,
        client,
        root,
        _tmp,
    } = start_session(&[gate.env()]).await;
    warm_up_watcher(&dev, &client, &base, &root.join("content/docs")).await;

    let edited = root.join("pages/index.tsx");
    let bundles_before = dev.bundles();
    let held = hold_bundle_for(&dev, &gate, &edited, || {
        fs::write(&edited, HOME_PAGE_V2).unwrap()
    })
    .await;
    get_render_on_request_while_held(
        &dev,
        &client,
        &gate,
        &base,
        "/docs/a",
        "held page edit",
        |b| b.contains("ALPHA-BODY-1"),
    )
    .await;
    // The edited page answers from the previous revision.
    get_while_held(
        &dev,
        &client,
        &gate,
        &format!("{base}/"),
        "held page edit",
        |b| b.contains("home") && !b.contains("HOME-V2"),
    )
    .await;
    gate.release();
    wait_for_line(&dev, held, REFRESH_DONE, "page refresh").await;

    assert_one_bundle_and_a_new_render(&dev, &client, &base, "/", bundles_before, |b| {
        b.contains("HOME-V2")
    })
    .await;
    // A page the edit does not reach keeps answering.
    poll_until(&dev, &client, &format!("{base}/docs/a"), "A", |b| {
        b.contains("ALPHA-BODY-1")
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shared_component_edit_keeps_answering_unrelated_requests_while_its_bundle_is_held() {
    let _lock = CrossBinaryE2eLock::acquire();
    let gate = BundleGate::new();
    let Session {
        dev,
        base,
        client,
        root,
        _tmp,
    } = start_session(&[gate.env()]).await;
    warm_up_watcher(&dev, &client, &base, &root.join("content/docs")).await;

    let edited = root.join("components/Banner.tsx");
    let bundles_before = dev.bundles();
    let held = hold_bundle_for(&dev, &gate, &edited, || {
        fs::write(
            &edited,
            "export function Banner() {\n  return <p class=\"banner\">BANNER-V2</p>;\n}\n",
        )
        .unwrap()
    })
    .await;
    // A page that uses the edited component renders on request through the
    // previous host: the previous revision, never a mix.
    get_render_on_request_while_held(
        &dev,
        &client,
        &gate,
        &base,
        "/docs/a",
        "held component edit",
        |b| b.contains("ALPHA-BODY-1") && b.contains("BANNER-V1"),
    )
    .await;
    gate.release();
    wait_for_line(&dev, held, REFRESH_DONE, "component refresh").await;

    // The bytes the previous host wrote during the hold are not kept as
    // fresh: the page is rendered again and shows the new component.
    assert_one_bundle_and_a_new_render(&dev, &client, &base, "/docs/a", bundles_before, |b| {
        b.contains("BANNER-V2") && b.contains("ALPHA-BODY-1")
    })
    .await;
    poll_until(&dev, &client, &format!("{base}/docs/b"), "B", |b| {
        b.contains("BANNER-V2") && b.contains("BETA-BODY-1")
    })
    .await;
}

/// A page edit whose bundle fails: unrelated requests answer while the
/// bundle is held, the previous revision keeps serving after the failure,
/// and the next good save recovers.
#[tokio::test(flavor = "multi_thread")]
async fn a_failing_edit_bundle_keeps_the_previous_revision_and_the_next_save_recovers() {
    let _lock = CrossBinaryE2eLock::acquire();
    let gate = BundleGate::new();
    let Session {
        dev,
        base,
        client,
        root,
        _tmp,
    } = start_session(&[gate.env()]).await;
    warm_up_watcher(&dev, &client, &base, &root.join("content/docs")).await;

    let edited = root.join("pages/index.tsx");
    let held = hold_bundle_for(&dev, &gate, &edited, || {
        fs::write(
            &edited,
            format!("import missing from \"@missing/edit-tick-fixture\";\nvoid missing;\n{HOME_PAGE_V2}"),
        )
        .unwrap()
    })
    .await;
    get_render_on_request_while_held(
        &dev,
        &client,
        &gate,
        &base,
        "/docs/a",
        "held failing edit",
        |b| b.contains("ALPHA-BODY-1"),
    )
    .await;
    gate.release();
    wait_for_line(&dev, held, EDIT_PREPARE_FAILED, "failed preparation").await;

    // The last good host keeps serving: the edited page's previous revision
    // and a page that renders on request.
    let home = poll_until(&dev, &client, &format!("{base}/"), "last good home", |b| {
        b.contains("home")
    })
    .await;
    assert!(!home.contains("HOME-V2"), "{home}\n{}", dev.logs());
    let b_renders = lazy_renders_of(&dev, "/docs/b");
    poll_until(
        &dev,
        &client,
        &format!("{base}/docs/b"),
        "B after failure",
        |b| b.contains("BETA-BODY-1"),
    )
    .await;
    assert!(
        lazy_renders_of(&dev, "/docs/b") > b_renders,
        "{}",
        dev.logs()
    );

    // The next good save recovers.
    fs::write(&edited, HOME_PAGE_V2).unwrap();
    poll_until(&dev, &client, &format!("{base}/"), "recovered home", |b| {
        b.contains("HOME-V2")
    })
    .await;
    poll_until(
        &dev,
        &client,
        &format!("{base}/docs/a"),
        "A after recovery",
        |b| b.contains("ALPHA-BODY-1"),
    )
    .await;
}

// ── #4993: a failed tick carries its page selection ──────────────────────

const TICK_FAILED: &str = "[zfb] rebuild tick failed";
const CARRY: &str = "[zfb-timing] failed-tick carry: ";
/// Unresolvable in the browser bundle only: the SSR bundle never sees a
/// client script, so no SSR generation is rejected and the
/// rejected-generation latch never reselects every route.
const BROKEN_CLIENT_SCRIPT: &str =
    "import missing from \"@missing/failed-tick-client\";\nconsole.log(missing);\n";

/// A broken client script fails each tick at its client-script pass: the
/// script's creation, then the removal of `c.mdx` (the failed runner is
/// carried until it succeeds). Removing the script fixes it. That tick
/// selects no page of its own and its refresh folds in only the `[slug]`
/// source whose routes changed, so the listing is rendered again only if
/// the failed removal tick carried its selection.
#[tokio::test(flavor = "multi_thread")]
async fn a_removal_during_a_broken_client_script_is_published_once_it_is_fixed() {
    let _lock = CrossBinaryE2eLock::acquire();
    let Session {
        dev,
        base,
        client,
        root,
        _tmp,
    } = start_session(&[]).await;
    let docs = root.join("content/docs");
    warm_up_watcher(&dev, &client, &base, &docs).await;
    // Rendered now, so it stays fresh on disk until a tick selects it.
    poll_until(&dev, &client, &format!("{base}/docs"), "listing", |b| {
        b.contains("LIST:Computed")
    })
    .await;
    poll_until(&dev, &client, &format!("{base}/docs/c"), "C", |_| true).await;

    let script = root.join("components/widget.client.ts");
    let failed = log_count(&dev, TICK_FAILED);
    fs::write(&script, BROKEN_CLIENT_SCRIPT).unwrap();
    wait_for_new_log(&dev, "broken client script", TICK_FAILED, failed).await;

    let failed = log_count(&dev, TICK_FAILED);
    let carries = log_count(&dev, CARRY);
    fs::remove_file(docs.join("c.mdx")).unwrap();
    wait_for_new_log(
        &dev,
        "removal while the script is broken",
        TICK_FAILED,
        failed,
    )
    .await;
    assert!(
        log_count(&dev, CARRY) > carries,
        "the removal tick reran the carried client-script pass\n{}",
        dev.logs()
    );

    fs::remove_file(&script).unwrap();
    poll_until_gone(&dev, &client, &format!("{base}/docs/c"), "removed C").await;
    poll_until(
        &dev,
        &client,
        &format!("{base}/docs"),
        "listing without C",
        |b| b.contains("LIST:Alpha") && !b.contains("LIST:Computed"),
    )
    .await;
    assert!(
        !dev.logs()
            .contains("generation recovered after a rejected refresh"),
        "no SSR generation was rejected, so the latch reselected nothing\n{}",
        dev.logs()
    );
}

// ── #5002: no discarded preparation while an entry carry is pending ──────

const DISCOVERY_DROPPED: &str = "[zfb-timing] discovery-prepare: dropped unadopted";
const EDIT_DROPPED: &str = "[zfb-timing] edit-prepare: dropped unadopted";
const STATIC_E: &str = "---\ntitle: Echo\n---\n\nECHO-STATIC-BODY\n";
/// Executable, so only a bundle that carries the entry can render it.
const EXECUTABLE_F: &str = "---\ntitle: Foxtrot\n---\n\nFOXTROT-{40 + 2}-BODY\n";

const DISCOVERY_DEFERRED: &str = "[zfb-timing] discovery-prepare: deferred";

/// The log of the tick that discovered `name`, from its `discovery:
/// created=` line to the `rebuild tick failed` that ends it. Keyed on the
/// discovery line rather than on the next failure, so a stray tick for an
/// earlier change cannot stand in for it.
async fn creation_tick(dev: &Dev, from: usize, name: &str) -> String {
    let start = Instant::now();
    while start.elapsed() < SCENARIO_DEADLINE {
        let log = dev.stderr();
        let rest = log.get(from..).unwrap_or_default();
        let discovery = rest.lines().find(|line| {
            line.starts_with("[zfb-timing] discovery: created=") && line.contains(name)
        });
        if let Some(line) = discovery {
            let at = rest.find(line).expect("line of rest");
            if let Some(end) = rest[at..].find(TICK_FAILED) {
                return rest[at..at + end + TICK_FAILED.len()].to_string();
            }
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
    panic!("no failed discovery tick for {name}\n{}", dev.logs());
}

/// While a broken client script keeps every tick failing at its
/// client-script pass, creating a static and an executable document
/// prepares nothing: each creation tick re-runs only the islands pass
/// (`zfb dev`'s browser-graph refresh), not the carried client-script pass,
/// so a bundle and candidate host prepared for it could only be dropped.
/// Removing the script re-runs the client scripts; that tick prepares the
/// carried refresh and publishes both entries and the listing.
#[tokio::test(flavor = "multi_thread")]
async fn creations_during_a_broken_client_script_bundle_nothing_until_it_is_fixed() {
    let _lock = CrossBinaryE2eLock::acquire();
    let Session {
        dev,
        base,
        client,
        root,
        _tmp,
    } = start_session(&[]).await;
    let docs = root.join("content/docs");
    warm_up_watcher(&dev, &client, &base, &docs).await;
    // Rendered now, so it stays fresh on disk until a tick selects it.
    poll_until(&dev, &client, &format!("{base}/docs"), "listing", |b| {
        b.contains("LIST:Alpha")
    })
    .await;

    let script = root.join("components/widget.client.ts");
    let failed = log_count(&dev, TICK_FAILED);
    fs::write(&script, BROKEN_CLIENT_SCRIPT).unwrap();
    wait_for_new_log(&dev, "broken client script", TICK_FAILED, failed).await;

    for (name, body) in [("e.md", STATIC_E), ("f.mdx", EXECUTABLE_F)] {
        let from = dev.stderr().len();
        fs::write(docs.join(name), body).unwrap();
        let tick = creation_tick(&dev, from, name).await;
        for needle in [BUNDLE_START, DISCOVERY_DROPPED, EDIT_DROPPED] {
            assert!(
                !tick.contains(needle),
                "the {name} tick carried the failed client-script pass and printed \
                 `{needle}`:\n{tick}\n{}",
                dev.logs()
            );
        }
        assert!(
            tick.contains(DISCOVERY_DEFERRED),
            "the {name} tick told discovery not to prepare:\n{tick}\n{}",
            dev.logs()
        );
    }

    fs::remove_file(&script).unwrap();
    poll_until(&dev, &client, &format!("{base}/docs/e"), "static E", |b| {
        b.contains("ECHO-STATIC-BODY") && b.contains("TITLE:Echo")
    })
    .await;
    poll_until(
        &dev,
        &client,
        &format!("{base}/docs/f"),
        "executable F",
        |b| b.contains("FOXTROT-42-BODY") && b.contains("TITLE:Foxtrot"),
    )
    .await;
    poll_until(
        &dev,
        &client,
        &format!("{base}/docs"),
        "listing with E and F",
        |b| b.contains("LIST:Echo") && b.contains("LIST:Foxtrot"),
    )
    .await;
}

// ── #4994: known-content registration vs the bundle's content snapshot ──

/// Executable like the `c.mdx` it replaces, so only a bundle that carries
/// the re-created entry can render it.
const RECREATED_C: &str = "---\ntitle: Reborn\n---\n\nREBORN-{40 + 2}-BODY\n";

/// The `tick(): kinds=[...]` entry for `name` in the first tick line at or
/// after `from` that names it.
async fn tick_kind_of(dev: &Dev, from: usize, name: &str, phase: &str) -> String {
    let needle = format!("tick(): kinds=[{name}:");
    let at = wait_for_line(dev, from, &needle, phase).await;
    dev.stderr()[at..]
        .split([',', ']'])
        .next()
        .unwrap_or_default()
        .to_string()
}

/// A collection file removed and re-created inside the removal tick's
/// window: after its bundle took the content baseline, snapshot and
/// metadata index (the gate sits after all three), before the discovery
/// refresh walks the collection membership it registers as known content.
/// The re-created file's own `Created` event then arrives for a path that is
/// already known, so it is normalized to an edit (`Modified`) and never
/// reaches discovery. The edit tick's content fast path compares the
/// collection metadata against the baseline the removal bundle committed,
/// which the file is absent from, so it rebundles: the re-created entry's
/// route answers with the new body and the listing shows its new title.
///
/// The registry is not the only reason the path is known: the removal
/// tick's render batch re-derives the graph's `Content` edges from a
/// membership walk of its own, also after the window, so the kind is
/// `Modified` even without the registration. What makes the outcome
/// correct is the baseline comparison, not the event kind.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_recreated_between_the_snapshot_and_the_membership_walk_is_published() {
    let _lock = CrossBinaryE2eLock::acquire();
    let gate = BundleGate::new();
    let Session {
        dev,
        base,
        client,
        root,
        _tmp,
    } = start_session(&[gate.env()]).await;
    let docs = root.join("content/docs");
    warm_up_watcher(&dev, &client, &base, &docs).await;
    // Rendered before the removal, so each must be rendered again from the
    // re-created file.
    poll_until(&dev, &client, &format!("{base}/docs"), "listing", |b| {
        b.contains("LIST:Computed")
    })
    .await;
    poll_until(&dev, &client, &format!("{base}/docs/c"), "C", |b| {
        b.contains("COMPUTED-42-VALUE")
    })
    .await;

    let target = docs.join("c.mdx");
    let held = hold_bundle_for(&dev, &gate, &target, || fs::remove_file(&target).unwrap()).await;
    fs::write(&target, RECREATED_C).unwrap();
    gate.release();

    let removal_done = wait_for_line(&dev, held, REFRESH_DONE, "removal refresh").await;
    let kind = tick_kind_of(&dev, removal_done, "c.mdx", "re-creation tick").await;
    assert_eq!(
        kind,
        "Modified",
        "the re-created file is already known after the removal tick, so its \
         Created event is normalized to an edit\n{}",
        dev.logs()
    );
    wait_for_line(&dev, removal_done, METADATA_REASON, "re-creation tick").await;

    poll_until(
        &dev,
        &client,
        &format!("{base}/docs/c"),
        "re-created C",
        |b| b.contains("REBORN-42-BODY") && b.contains("TITLE:Reborn"),
    )
    .await;
    poll_until(
        &dev,
        &client,
        &format!("{base}/docs"),
        "listing with the re-created C",
        |b| b.contains("LIST:Reborn") && !b.contains("LIST:Computed"),
    )
    .await;
}

/// Writes a file before `zfb dev` starts, dated well before boot so no
/// startup baseline or watch-arm reconcile treats it as an edit.
fn write_before_boot(path: &Path, source: &str) {
    fs::write(path, source).unwrap();
    fs::File::open(path)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(100))
        .unwrap();
}

/// Mid-session revisions with strictly increasing whole-second mtimes.
///
/// notify 8.2.2's `PollWatcher` (content comparison off) stores every
/// whole-second mtime it samples and reports a modification only when a
/// later sample is strictly newer. A scan can land between a write and a
/// later timestamp adjustment and store the write's own mtime (#5046), so
/// each stamp is later than both that mtime and every earlier stamp.
#[derive(Default)]
struct Revisions {
    last_second: std::cell::Cell<u64>,
}

impl Revisions {
    /// Rewrites `path` in place, keeping its inode.
    fn edit_in_place(&self, path: &Path, source: &str) {
        fs::write(path, source).unwrap();
        self.stamp(path);
    }

    /// Replaces `path` with a complete, already-stamped revision staged
    /// outside the watched site, in one rename.
    fn replace_atomically(&self, staging: &Path, path: &Path, source: &str) {
        fs::write(staging, source).unwrap();
        self.stamp(staging);
        fs::rename(staging, path).unwrap();
    }

    fn stamp(&self, path: &Path) {
        let written = fs::metadata(path)
            .unwrap()
            .modified()
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let second = written.max(self.last_second.get()) + 1;
        self.last_second.set(second);
        fs::File::open(path)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(second))
            .unwrap();
    }
}

async fn exercise_mdx_map(poll: bool) {
    let _lock = CrossBinaryE2eLock::acquire();
    let session = start_configured_session(&[], |root| {
        if poll {
            let config = root.join("zfb.config.json");
            let mut cfg: serde_json::Value =
                serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
            cfg["watchPollFallback"] = true.into();
            cfg["watchPollIntervalMs"] = 250.into();
            fs::write(config, cfg.to_string()).unwrap();
        }
        fs::write(
            root.join("content/docs/a.md"),
            "---\ntitle: Alpha\n---\n\n*probe*\n",
        )
        .unwrap();
        let page = root.join("pages/docs/[slug].tsx");
        let code = fs::read_to_string(&page).unwrap().replace(
            "<prepared.Content />",
            r#"<prepared.Content />
            <prepared.Content components={{ em: ({ children }) => <em>local-{children}</em> }} />"#,
        );
        fs::write(page, code).unwrap();

        // The home page already imports this module, so an unknown-file
        // fallback cannot accidentally select the docs page for its edits.
        write_before_boot(
            &root.join("components/Label.ts"),
            "export const label = 'first';",
        );
        fs::write(
            root.join("pages/index.tsx"),
            r#"import { label } from "../components/Label";
export default function Home() { return <html><body>home {label}</body></html>; }"#,
        )
        .unwrap();
    })
    .await;
    let Session {
        dev,
        base,
        client,
        root,
        ..
    } = &session;
    warm_up_watcher(dev, client, base, &root.join("content/docs")).await;
    let url = format!("{base}/docs/a");
    let expect = async |marker: &str| {
        poll_until(dev, client, &url, marker, |body| {
            body.contains(&format!("<em>{marker}probe</em>"))
                && body.contains("<em>local-probe</em>")
        })
        .await;
    };
    let map = root.join("mdx-components.tsx");
    let source = |name: &str| {
        format!(
            r#"import {{ label }} from "./components/Label";
export default {{ em: ({{children}}) => <em>{name}-{{label}}-{{children}}</em> }};"#
        )
    };
    let revisions = Revisions::default();
    expect("").await;
    revisions.edit_in_place(&map, &source("created"));
    expect("created-first-").await;
    revisions.edit_in_place(&map, &source("edited"));
    expect("edited-first-").await;
    // Staged beside the site, on the same filesystem, so the rename is atomic.
    let staging = root.parent().unwrap().join("mdx-components.staged");
    revisions.replace_atomically(&staging, &map, &source("replaced"));
    expect("replaced-first-").await;
    revisions.edit_in_place(
        &root.join("components/Label.ts"),
        "export const label = 'second';",
    );
    expect("replaced-second-").await;
    fs::remove_file(&map).unwrap();
    expect("").await;
    revisions.edit_in_place(&map, &source("recreated"));
    expect("recreated-second-").await;
    let failures = log_count(dev, TICK_FAILED);
    revisions.edit_in_place(&map, "export default { em: ");
    wait_for_new_log(dev, "invalid MDX map", TICK_FAILED, failures).await;
    // A failed edit-tick bundle is never adopted, and requests keep answering
    // from the live host while any tick bundles. The write and its stamp can
    // tick twice, so every answer until the correction is served must be
    // the last good page; one must arrive before the correction is written.
    let marked = |marker: &str, body: &str| {
        body.contains(&format!("<em>{marker}probe</em>")) && body.contains("<em>local-probe</em>")
    };
    let last_good = |body: &str| marked("recreated-second-", body);
    poll_until_only(dev, client, &url, "invalid MDX map", last_good, |_| false).await;
    revisions.edit_in_place(&map, &source("recovered"));
    poll_until_only(
        dev,
        client,
        &url,
        "corrected MDX map",
        |body| marked("recovered-second-", body),
        last_good,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn root_mdx_map_changes_reach_served_content_native() {
    exercise_mdx_map(false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn root_mdx_map_changes_reach_served_content_poll() {
    exercise_mdx_map(true).await;
}
