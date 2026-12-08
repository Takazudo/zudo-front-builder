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
//! Spawns `zfb dev`: flock-adopting, registered in nextest's
//! `e2e-heavy-locked` group. Not `#[ignore]`d.

#![cfg(unix)]

use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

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

async fn poll_until(
    dev: &Dev,
    client: &reqwest::Client,
    url: &str,
    phase: &str,
    accept: impl Fn(&str) -> bool,
) -> String {
    let start = Instant::now();
    let mut last = String::from("(no response)");
    while start.elapsed() < SCENARIO_DEADLINE {
        if let Some((status, body)) = get(client, url).await {
            if status == 200 && accept(&body) {
                return body;
            }
            last = format!("{status}: {body}");
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
    panic!("{phase}: {url} never matched; last: {last}\n{}", dev.logs());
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

#[tokio::test(flavor = "multi_thread")]
async fn content_bodies_are_prepared_on_demand_without_rebundling() {
    let _lock = CrossBinaryE2eLock::acquire();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("site");
    copy_dir(&fixture_dir(), &root);
    let docs = root.join("content/docs");

    let stdout = root.join(".zfb-dev-stdout.log");
    let stderr = root.join(".zfb-dev-stderr.log");
    let mut command = Command::new(zfb_binary!());
    command
        .args(["dev", "--port", "0"])
        .current_dir(&root)
        .env("ZFB_DEV_TIMING", "1")
        .env("ZFB_DEV_BOOT_LAZY", "cold")
        .env("ZFB_DEV_CONTENT_RETAINED", "1")
        .env_remove("ZFB_DEV_EAGER")
        .env_remove("ZFB_LAZY_DEV_RENDER")
        .env_remove("ZFB_DEV_DEFER_BUNDLE")
        .stdout(Stdio::from(fs::File::create(&stdout).unwrap()))
        .stderr(Stdio::from(fs::File::create(&stderr).unwrap()))
        .process_group(0);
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

    // The watcher must be live before the measured edits: rewrite a
    // dedicated entry until its tick is observed.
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
        &dev,
        &client,
        &format!("{base}/docs/__warmup"),
        "warmup served",
        |b| b.contains(&format!("Warmup revision {revision}.")),
    )
    .await;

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
