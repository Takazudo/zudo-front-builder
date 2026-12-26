//! Observable-delivery integration tests for
//! [`zfb_watcher::Watcher::sync_recursive_dir_watches`] (issue #1801,
//! epic #1799 — CSS sibling mirror roots).
//!
//! Every contract assertion here is DELIVERY-level: a live `notify`
//! watcher over real tempdir filesystems, asserting what arrives (or
//! provably does not arrive) on the debounced receiver. Registration
//! state alone proves nothing about suppression, so no test stops at
//! "the root is in the watched set".
//!
//! ## How absence is proven without fixed sleeps
//!
//! All waits are condition-keyed (CLAUDE.md deflaking rules; macOS
//! FSEvents has a per-stream startup dead window that fixed sleeps
//! cannot reliably clear):
//!
//! 1. **Prove the stream live first** ([`sentinel_round_trip`], the
//!    `zfb_test_utils::watcher_live_handshake` pattern): fresh-named
//!    marker files are written until one is delivered. Without this, a
//!    "suppressed" write could really have been eaten by the dead
//!    window and the test would pass against a broken filter.
//! 2. **Doubted write, then sentinel round trip**: the doubted write
//!    happens BEFORE the sentinel writes on the same live stream, so if
//!    the doubted path were delivered at all, its debounce entry would
//!    be flushed no later than the drain that releases the sentinel.
//! 3. **Batch-tail drain** ([`drain_batch_tail`]): emission order
//!    within one drain batch is arbitrary (HashMap iteration), so a
//!    same-batch straggler can follow the sentinel; the tail drain
//!    (quiet-window plus absolute failure bound) collects
//!    it before the absence assertion runs.
//!
//! Timeouts below are give-up failsafes bounding runtime on a
//! regression — never proof deadlines.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tempfile::tempdir;
use tokio::sync::mpsc;
use zfb_test_utils::{watcher_live_handshake, HandshakeOpts, TestPhase};
use zfb_watcher::{Change, Watcher};

const DEBOUNCE: Duration = Duration::from_millis(50);
/// Give-up failsafe for each handshake/sentinel round trip.
const ROUND_TRIP_DEADLINE: Duration = Duration::from_secs(10);
/// The command layer's skip list is private to the `zfb` crate by design
/// (contract point 1) — the API takes the names as a parameter, so the
/// tests supply their own.
const SKIPS: [&str; 3] = ["node_modules", "dist", "target"];

/// Write fresh-named sentinel files directly into `sentinel_dir` until one
/// is delivered, collecting EVERY change seen along the way (absence
/// assertions run over the returned vec). Handshake-shaped so a freshly
/// created or rebuilt FSEvents stream's startup dead window cannot flake
/// the round trip. Also serves as the prove-live step: `sentinel_dir` must
/// be inside the watch scope under test, and a `live` result IS the
/// delivery proof for that scope.
async fn sentinel_round_trip(
    rx: &mut mpsc::Receiver<Change>,
    sentinel_dir: &Path,
    label: &str,
) -> Vec<Change> {
    let _phase = TestPhase::new(format!("sentinel:{label}"));
    let marker = format!("sentinel-{label}-");
    let mut seen = Vec::new();
    let res = watcher_live_handshake(
        HandshakeOpts::new(ROUND_TRIP_DEADLINE),
        |idx| {
            std::fs::write(
                sentinel_dir.join(format!("sentinel-{label}-{idx}.txt")),
                b"sentinel",
            )
            .expect("write sentinel file");
        },
        || {
            for _ in 0..256 {
                match rx.try_recv() {
                    Ok(change) => {
                        let hit = change.path.parent() == Some(sentinel_dir)
                            && change
                                .path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .is_some_and(|n| n.starts_with(&marker));
                        seen.push(change);
                        if hit {
                            return true;
                        }
                    }
                    Err(_) => return false,
                }
            }
            false
        },
    )
    .await;
    assert!(
        res.live,
        "sentinel under {sentinel_dir:?} never delivered ({label}); \
         collected so far: {seen:#?}",
    );
    seen
}

/// Drain the tail of the current flush batch: keep receiving until the
/// channel has been quiet for a few debounce windows. Bounded by
/// consecutive silence, with a separate absolute give-up bound. Continuous
/// traffic is a failure, never evidence of absence (#4294).
async fn drain_batch_tail(rx: &mut mpsc::Receiver<Change>) -> Vec<Change> {
    drain_tail(rx, DEBOUNCE * 4, ROUND_TRIP_DEADLINE).await
}

async fn drain_tail(
    rx: &mut mpsc::Receiver<Change>,
    quiet: Duration,
    budget: Duration,
) -> Vec<Change> {
    let mut tail = Vec::new();
    let _phase = TestPhase::new("drain-batch-tail");
    let deadline = tokio::time::Instant::now() + budget;
    loop {
        assert!(
            tokio::time::Instant::now() < deadline,
            "batch tail never became quiet within {budget:?}; received {} changes; last={:?}",
            tail.len(),
            tail.last()
        );
        match tokio::time::timeout_at(deadline, tokio::time::timeout(quiet, rx.recv())).await {
            Ok(Ok(Some(change))) => tail.push(change),
            Ok(Err(_)) => {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "batch tail quiet observed after absolute budget {budget:?}"
                );
                break;
            }
            Ok(Ok(None)) => panic!("watcher channel closed while draining batch tail"),
            Err(_) => panic!(
                "batch tail exceeded {budget:?}; received {} changes; last={:?}",
                tail.len(),
                tail.last()
            ),
        }
    }
    tail
}

fn assert_none_under(changes: &[Change], forbidden: &Path, context: &str) {
    let offenders: Vec<&Change> = changes
        .iter()
        .filter(|change| change.path.starts_with(forbidden))
        .collect();
    assert!(
        offenders.is_empty(),
        "{context}: nothing under {forbidden:?} may be delivered, got {offenders:#?}",
    );
}

/// `true` when `path` lies strictly below `dir`. `Path::starts_with` is
/// component-aware, so `dir-other` never counts as below `dir`.
fn is_strict_descendant(path: &Path, dir: &Path) -> bool {
    path != dir && path.starts_with(dir)
}

/// Non-recursive counterpart of [`assert_none_under`] for a direct child
/// `dir` of a non-recursively watched parent: notify delivers events for
/// the watched dir and its direct children (its FSEvents backend checks
/// `path == watched || path.parent() == watched`), so `dir` itself may
/// legally appear (#4765), while anything strictly below it may not.
fn assert_no_strict_descendants(changes: &[Change], dir: &Path, context: &str) {
    let offenders: Vec<&Change> = changes
        .iter()
        .filter(|change| is_strict_descendant(&change.path, dir))
        .collect();
    assert!(
        offenders.is_empty(),
        "{context}: nothing strictly below {dir:?} may be delivered, got {offenders:#?}",
    );
}

/// Workspace layout shared by the tests: a canonicalized tempdir holding a
/// project (`app/` with a `pages` boot root) plus whatever sibling dirs a
/// test creates next to it. Canonicalized up front because FSEvents
/// reports canonical paths (`/var/…` → `/private/var/…`).
fn workspace() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempdir().expect("tempdir");
    let ws = tmp.path().canonicalize().expect("canonicalize tempdir");
    let project = ws.join("app");
    std::fs::create_dir_all(project.join("pages")).expect("pages boot root");
    (tmp, ws, project)
}

fn start_watcher(project: &Path) -> (Watcher, mpsc::Receiver<Change>) {
    let _phase = TestPhase::new("watcher-start");
    Watcher::start_with_debounce(project, std::iter::once("pages"), DEBOUNCE)
        .expect("watcher start")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn synced_root_delivers_nested_allowed_edit_and_reports_new_root() {
    let (_tmp, ws, project) = workspace();
    let sib = ws.join("sib");
    std::fs::create_dir_all(sib.join("src/deep")).expect("sibling dirs");

    let (mut watcher, mut rx) = start_watcher(&project);
    let newly = {
        let _phase = TestPhase::new("sync_recursive_dir_watches");
        watcher.sync_recursive_dir_watches([&sib], SKIPS)
    };
    assert_eq!(newly, vec![sib.clone()], "a fresh root must report as new");

    // The sentinel round trip in the nested dir IS the delivery proof: a
    // deep allowed edit reaches the receiver.
    sentinel_round_trip(&mut rx, &sib.join("src/deep"), "nested-allowed").await;

    {
        let _phase = TestPhase::new("watcher-shutdown-including-backend-drop");
        watcher.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skip_dir_edits_at_any_depth_are_suppressed() {
    let (_tmp, ws, project) = workspace();
    let sib = ws.join("sib");
    let shallow_skip = sib.join("node_modules");
    let deep_skip = sib.join("a/b/target");
    std::fs::create_dir_all(sib.join("src")).expect("src dir");
    std::fs::create_dir_all(shallow_skip.join("pkg")).expect("node_modules dir");
    std::fs::create_dir_all(deep_skip.join("deep")).expect("deep target dir");

    let (mut watcher, mut rx) = start_watcher(&project);
    {
        let _phase = TestPhase::new("sync_recursive_dir_watches");
        watcher.sync_recursive_dir_watches([&sib], SKIPS)
    };

    // Prove the sibling stream is live BEFORE the doubted writes — without
    // this, suppression is indistinguishable from the FSEvents dead window.
    sentinel_round_trip(&mut rx, &sib.join("src"), "live").await;

    // Doubted writes: one directly under a skip dir, one deep below a skip
    // dir that itself sits deep below the root.
    std::fs::write(shallow_skip.join("pkg/index.js"), b"module").expect("write shallow skip");
    std::fs::write(deep_skip.join("deep/out.o"), b"obj").expect("write deep skip");

    let mut seen = sentinel_round_trip(&mut rx, &sib.join("src"), "after-doubt").await;
    seen.extend(drain_batch_tail(&mut rx).await);
    assert_none_under(&seen, &shallow_skip, "skip dir at depth 1");
    assert_none_under(&seen, &deep_skip, "skip dir at depth 3");

    {
        let _phase = TestPhase::new("watcher-shutdown-including-backend-drop");
        watcher.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skip_dir_created_after_registration_stays_suppressed() {
    let (_tmp, ws, project) = workspace();
    let sib = ws.join("sib");
    std::fs::create_dir_all(sib.join("src")).expect("src dir");

    let (mut watcher, mut rx) = start_watcher(&project);
    {
        let _phase = TestPhase::new("sync_recursive_dir_watches");
        watcher.sync_recursive_dir_watches([&sib], SKIPS)
    };
    sentinel_round_trip(&mut rx, &sib.join("src"), "live").await;

    // The skip dir is born AFTER registration: both the directory-create
    // events and the file write beneath it must stay suppressed (matching
    // is by component name on delivery, not by a registration-time walk).
    let late_dist = sib.join("dist");
    std::fs::create_dir_all(late_dist.join("assets")).expect("late dist dir");
    std::fs::write(late_dist.join("assets/bundle.css"), b".x{}").expect("write in late dist");

    let mut seen = sentinel_round_trip(&mut rx, &sib.join("src"), "after-doubt").await;
    seen.extend(drain_batch_tail(&mut rx).await);
    assert_none_under(&seen, &late_dist, "skip dir created after registration");

    {
        let _phase = TestPhase::new("watcher-shutdown-including-backend-drop");
        watcher.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn near_name_directories_are_not_suppressed() {
    let (_tmp, ws, project) = workspace();
    let sib = ws.join("sib");
    std::fs::create_dir_all(sib.join("distress")).expect("distress dir");
    std::fs::create_dir_all(sib.join("node_module")).expect("node_module dir");

    let (mut watcher, mut rx) = start_watcher(&project);
    {
        let _phase = TestPhase::new("sync_recursive_dir_watches");
        watcher.sync_recursive_dir_watches([&sib], SKIPS)
    };

    // Component matching is exact: `distress` (superstring) and
    // `node_module` (substring) must both deliver. The round trips write
    // INTO those dirs, so arrival is the proof.
    sentinel_round_trip(&mut rx, &sib.join("distress"), "distress").await;
    sentinel_round_trip(&mut rx, &sib.join("node_module"), "node-module").await;

    {
        let _phase = TestPhase::new("watcher-shutdown-including-backend-drop");
        watcher.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dependency_parent_root_upgrades_to_recursive() {
    let (_tmp, ws, project) = workspace();
    let sib_lib = ws.join("sib/lib");
    std::fs::create_dir_all(sib_lib.join("deep")).expect("sibling lib dirs");
    let dependency = sib_lib.join("helper.ts");
    std::fs::write(&dependency, "export const marker = 'one';\n").expect("seed dep");

    let (mut watcher, mut rx) = start_watcher(&project);

    // Baseline: the #1678 file-parent, NON-recursive registration.
    let dep_parents = {
        let _phase = TestPhase::new("watch_additional_files");
        watcher.watch_additional_files([&dependency])
    };
    assert_eq!(dep_parents, vec![sib_lib.clone()]);
    sentinel_round_trip(&mut rx, &sib_lib, "baseline-live").await;

    // Grandchildren are NOT delivered by the non-recursive parent watch.
    // `deep` itself is a direct child and may legally be reported (#4765).
    std::fs::write(sib_lib.join("deep/inner.ts"), b"deep").expect("write deep pre-upgrade");
    let mut seen = sentinel_round_trip(&mut rx, &sib_lib, "pre-upgrade").await;
    seen.extend(drain_batch_tail(&mut rx).await);
    assert_no_strict_descendants(&seen, &sib_lib.join("deep"), "non-recursive baseline");

    // Upgrade: the same dir as a recursive root. It must NOT be deduped
    // away by the existing non-recursive registration, and must report.
    let newly = {
        let _phase = TestPhase::new("sync_recursive_dir_watches");
        watcher.sync_recursive_dir_watches([&sib_lib], SKIPS)
    };
    assert_eq!(
        newly,
        vec![sib_lib.clone()],
        "a previously non-recursive dir must upgrade and report as new"
    );

    // A deep sentinel arriving proves the upgrade delivered recursion
    // (handshake retries absorb the rebuilt stream's startup dead window).
    sentinel_round_trip(&mut rx, &sib_lib.join("deep"), "post-upgrade").await;

    {
        let _phase = TestPhase::new("watcher-shutdown-including-backend-drop");
        watcher.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn overlapping_and_canonical_alias_roots_register_once() {
    let tmp = tempdir().expect("tempdir");
    // Deliberately NOT canonicalized: on macOS `/var/…` vs `/private/var/…`
    // gives a real canonical alias pair for free. (On hosts where the
    // tempdir is already canonical the spellings coincide and this test
    // still passes — the alias arm is then covered by the macOS runs.)
    let ws_raw = tmp.path().to_path_buf();
    let ws = tmp.path().canonicalize().expect("canonicalize tempdir");
    let project = ws.join("app");
    std::fs::create_dir_all(project.join("pages")).expect("pages boot root");
    let sib_raw = ws_raw.join("sib");
    let sib = ws.join("sib");
    std::fs::create_dir_all(sib.join("nested/src")).expect("sibling dirs");
    std::fs::create_dir_all(sib.join("src")).expect("sibling src");
    std::fs::create_dir_all(sib.join("node_modules")).expect("sibling node_modules");

    let (mut watcher, mut rx) = start_watcher(&project);

    // Three spellings of overlapping coverage → exactly ONE registration.
    let newly = {
        let _phase = TestPhase::new("sync_recursive_dir_watches");
        watcher.sync_recursive_dir_watches([&sib, &sib_raw, &sib.join("nested")], SKIPS)
    };
    assert_eq!(
        newly,
        vec![sib.clone()],
        "alias + nested roots must collapse to one registration"
    );

    // Idempotent: same desired set again registers nothing.
    let again = {
        let _phase = TestPhase::new("sync_recursive_dir_watches");
        watcher.sync_recursive_dir_watches([&sib, &sib_raw, &sib.join("nested")], SKIPS)
    };
    assert!(
        again.is_empty(),
        "repeat sync must be a no-op, got {again:?}"
    );

    // Re-spelled desired set (raw alias only) keeps the registration.
    let respelled = {
        let _phase = TestPhase::new("sync_recursive_dir_watches");
        watcher.sync_recursive_dir_watches([&sib_raw], SKIPS)
    };
    assert!(
        respelled.is_empty(),
        "an alias spelling of a kept root must not re-register, got {respelled:?}"
    );

    // Delivery survives the re-spelled sync, and the skip filter still
    // matches the canonical event paths.
    sentinel_round_trip(&mut rx, &sib.join("nested/src"), "live").await;
    std::fs::write(sib.join("node_modules/pkg.js"), b"m").expect("write skip doubt");
    let mut seen = sentinel_round_trip(&mut rx, &sib.join("src"), "after-doubt").await;
    seen.extend(drain_batch_tail(&mut rx).await);
    assert_none_under(
        &seen,
        &sib.join("node_modules"),
        "skip under alias-kept root",
    );

    {
        let _phase = TestPhase::new("watcher-shutdown-including-backend-drop");
        watcher.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconciled_away_root_stops_delivering_and_only_new_roots_report() {
    let (_tmp, ws, project) = workspace();
    let alpha = ws.join("alpha");
    let beta = ws.join("beta");
    std::fs::create_dir_all(alpha.join("src")).expect("alpha dirs");
    std::fs::create_dir_all(beta.join("src")).expect("beta dirs");

    let (mut watcher, mut rx) = start_watcher(&project);

    // Growth reporting: the kept root never re-reports.
    let first = {
        let _phase = TestPhase::new("sync_recursive_dir_watches");
        watcher.sync_recursive_dir_watches([&beta], SKIPS)
    };
    assert_eq!(first, vec![beta.clone()]);
    let second = {
        let _phase = TestPhase::new("sync_recursive_dir_watches");
        watcher.sync_recursive_dir_watches([&alpha, &beta], SKIPS)
    };
    assert_eq!(
        second,
        vec![alpha.clone()],
        "only the genuinely new root reports on a grown set"
    );

    // Prove BOTH streams live, then settle so no straggler marker from the
    // alpha round trip can pollute the absence collection below.
    sentinel_round_trip(&mut rx, &alpha.join("src"), "alpha-live").await;
    sentinel_round_trip(&mut rx, &beta.join("src"), "beta-live").await;
    drain_batch_tail(&mut rx).await;

    // Replace semantics: alpha falls out of the desired set.
    let third = {
        let _phase = TestPhase::new("sync_recursive_dir_watches");
        watcher.sync_recursive_dir_watches([&beta], SKIPS)
    };
    assert!(
        third.is_empty(),
        "shrinking must report nothing, got {third:?}"
    );

    // The doubted write lands under the reconciled-away root; the sentinel
    // rides the still-live beta stream.
    std::fs::write(alpha.join("src/gone.ts"), b"dead root").expect("write under retired root");
    let mut seen = sentinel_round_trip(&mut rx, &beta.join("src"), "after-retire").await;
    seen.extend(drain_batch_tail(&mut rx).await);
    assert_none_under(&seen, &alpha, "reconciled-away root");

    {
        let _phase = TestPhase::new("watcher-shutdown-including-backend-drop");
        watcher.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn boot_covered_root_registers_nothing_and_boot_delivery_is_unfiltered() {
    let (_tmp, _ws, project) = workspace();
    let pages_sub = project.join("pages/sub");
    // A dir literally named like a skip entry, inside the boot root.
    std::fs::create_dir_all(pages_sub.join("dist")).expect("pages sub dirs");

    let (mut watcher, mut rx) = start_watcher(&project);

    // Covered by the boot recursive root: nothing to register, nothing to
    // report — and crucially, nothing to filter.
    let newly = {
        let _phase = TestPhase::new("sync_recursive_dir_watches");
        watcher.sync_recursive_dir_watches([&pages_sub], SKIPS)
    };
    assert!(
        newly.is_empty(),
        "a boot-covered root must not register, got {newly:?}"
    );

    sentinel_round_trip(&mut rx, &project.join("pages"), "boot-live").await;

    // The superset invariant, observed: boot-root traffic is NEVER
    // narrowed, even under a `dist` component the skip list names. The
    // round trip writes INTO that dir, so arrival is the proof.
    sentinel_round_trip(&mut rx, &pages_sub.join("dist"), "boot-dist-delivers").await;

    {
        let _phase = TestPhase::new("watcher-shutdown-including-backend-drop");
        watcher.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retired_root_that_is_a_dependency_parent_keeps_direct_child_delivery() {
    let (_tmp, ws, project) = workspace();
    let sib_lib = ws.join("sib/lib");
    std::fs::create_dir_all(sib_lib.join("deep")).expect("sibling lib dirs");
    let dependency = sib_lib.join("helper.ts");
    std::fs::write(&dependency, "export const marker = 'one';\n").expect("seed dep");

    let (mut watcher, mut rx) = start_watcher(&project);
    assert_eq!(
        {
            let _phase = TestPhase::new("watch_additional_files");
            watcher.watch_additional_files([&dependency])
        },
        vec![sib_lib.clone()]
    );

    // Upgrade to recursive, prove deep delivery, then settle so straggler
    // deep markers cannot pollute the post-retire absence collection.
    assert_eq!(
        {
            let _phase = TestPhase::new("sync_recursive_dir_watches");
            watcher.sync_recursive_dir_watches([&sib_lib], SKIPS)
        },
        vec![sib_lib.clone()]
    );
    sentinel_round_trip(&mut rx, &sib_lib.join("deep"), "recursive-live").await;
    drain_batch_tail(&mut rx).await;

    // Retire the root. Because the same dir doubles as a #1678 dependency
    // parent, retirement must DOWNGRADE (not unwatch): direct children keep
    // delivering, recursion stops.
    let retired = {
        let _phase = TestPhase::new("sync_recursive_dir_watches");
        watcher.sync_recursive_dir_watches(std::iter::empty::<&Path>(), SKIPS)
    };
    assert!(
        retired.is_empty(),
        "retiring reports nothing, got {retired:?}"
    );

    // Direct-child delivery survives (the dependency consumer's coverage).
    sentinel_round_trip(&mut rx, &sib_lib, "post-retire-live").await;

    // Recursive delivery is gone.
    std::fs::write(sib_lib.join("deep/gone.ts"), b"deep").expect("write deep post-retire");
    let mut seen = sentinel_round_trip(&mut rx, &sib_lib, "after-doubt").await;
    seen.extend(drain_batch_tail(&mut rx).await);
    assert_no_strict_descendants(&seen, &sib_lib.join("deep"), "retired recursion");

    {
        let _phase = TestPhase::new("watcher-shutdown-including-backend-drop");
        watcher.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shrinking_to_a_nested_root_keeps_nested_coverage_and_drops_the_rest() {
    // Overlap transition /sib → /sib/sub: the outer root's unwatch must not
    // strip the surviving nested root's coverage (on inotify an unwatch
    // removes every watch entry underneath it — the retire path re-registers
    // surviving roots nested under a retired one).
    let (_tmp, ws, project) = workspace();
    let sib = ws.join("sib");
    let sub = sib.join("sub");
    std::fs::create_dir_all(sub.join("deep")).expect("nested dirs");
    std::fs::create_dir_all(sib.join("other")).expect("outer-only dir");

    let (mut watcher, mut rx) = start_watcher(&project);
    assert_eq!(
        {
            let _phase = TestPhase::new("sync_recursive_dir_watches");
            watcher.sync_recursive_dir_watches([&sib], SKIPS)
        },
        vec![sib.clone()]
    );
    sentinel_round_trip(&mut rx, &sub.join("deep"), "outer-live").await;
    drain_batch_tail(&mut rx).await;

    // Shrink: only the nested root stays desired. It was covered by the
    // outer root before, so it registers (and reports) now.
    assert_eq!(
        {
            let _phase = TestPhase::new("sync_recursive_dir_watches");
            watcher.sync_recursive_dir_watches([&sub], SKIPS)
        },
        vec![sub.clone()]
    );

    // Nested coverage survives the outer root's retirement.
    sentinel_round_trip(&mut rx, &sub.join("deep"), "nested-live").await;

    // The outer-only subtree stops delivering.
    std::fs::write(sib.join("other/gone.ts"), b"outer only").expect("write outer-only");
    let mut seen = sentinel_round_trip(&mut rx, &sub.join("deep"), "after-doubt").await;
    seen.extend(drain_batch_tail(&mut rx).await);
    assert_none_under(&seen, &sib.join("other"), "retired outer subtree");

    {
        let _phase = TestPhase::new("watcher-shutdown-including-backend-drop");
        watcher.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn growing_to_an_outer_root_transfers_nested_coverage_without_unwatch() {
    // Overlap transition /sib/sub → /sib: the nested root's registration is
    // covered by the new outer root, so retirement is a pure coverage
    // transfer (no unwatch — on inotify it would strip shared descriptors).
    let (_tmp, ws, project) = workspace();
    let sib = ws.join("sib");
    let sub = sib.join("sub");
    std::fs::create_dir_all(sub.join("deep")).expect("nested dirs");
    std::fs::create_dir_all(sib.join("other")).expect("outer-only dir");

    let (mut watcher, mut rx) = start_watcher(&project);
    assert_eq!(
        {
            let _phase = TestPhase::new("sync_recursive_dir_watches");
            watcher.sync_recursive_dir_watches([&sub], SKIPS)
        },
        vec![sub.clone()]
    );
    sentinel_round_trip(&mut rx, &sub.join("deep"), "nested-live").await;

    assert_eq!(
        {
            let _phase = TestPhase::new("sync_recursive_dir_watches");
            watcher.sync_recursive_dir_watches([&sib], SKIPS)
        },
        vec![sib.clone()]
    );

    // Both the previously-nested subtree and the newly-covered outer
    // subtree deliver after the transition.
    sentinel_round_trip(&mut rx, &sub.join("deep"), "still-live").await;
    sentinel_round_trip(&mut rx, &sib.join("other"), "outer-live").await;

    {
        let _phase = TestPhase::new("watcher-shutdown-including-backend-drop");
        watcher.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retiring_outer_root_restores_nested_dependency_parent_watch() {
    // A #1678 dependency parent NESTED under a retired outer root: on
    // inotify the outer unwatch removes the dependency dir's entry too, so
    // the retire path must re-register it (collateral repair).
    let (_tmp, ws, project) = workspace();
    let sib = ws.join("sib");
    let sib_lib = sib.join("lib");
    std::fs::create_dir_all(sib_lib.join("deep")).expect("sibling lib dirs");
    let dependency = sib_lib.join("helper.ts");
    std::fs::write(&dependency, "export const marker = 'one';\n").expect("seed dep");

    let (mut watcher, mut rx) = start_watcher(&project);
    assert_eq!(
        {
            let _phase = TestPhase::new("watch_additional_files");
            watcher.watch_additional_files([&dependency])
        },
        vec![sib_lib.clone()]
    );
    assert_eq!(
        {
            let _phase = TestPhase::new("sync_recursive_dir_watches");
            watcher.sync_recursive_dir_watches([&sib], SKIPS)
        },
        vec![sib.clone()]
    );
    sentinel_round_trip(&mut rx, &sib_lib.join("deep"), "recursive-live").await;
    drain_batch_tail(&mut rx).await;

    let retired = {
        let _phase = TestPhase::new("sync_recursive_dir_watches");
        watcher.sync_recursive_dir_watches(std::iter::empty::<&Path>(), SKIPS)
    };
    assert!(
        retired.is_empty(),
        "retiring reports nothing, got {retired:?}"
    );

    // The dependency parent's direct-children delivery survives the outer
    // root's retirement.
    sentinel_round_trip(&mut rx, &sib_lib, "dep-live").await;

    // Recursion below the dependency parent (and the rest of the retired
    // subtree) is gone.
    std::fs::write(sib_lib.join("deep/gone.ts"), b"deep").expect("write deep post-retire");
    std::fs::write(sib.join("elsewhere.ts"), b"outer").expect("write outer post-retire");
    let mut seen = sentinel_round_trip(&mut rx, &sib_lib, "after-doubt").await;
    seen.extend(drain_batch_tail(&mut rx).await);
    assert_none_under(
        &seen,
        &sib_lib.join("deep"),
        "retired recursion below dep parent",
    );
    assert!(
        !seen.iter().any(|c| c.path == sib.join("elsewhere.ts")),
        "retired outer root must stop delivering, got {seen:#?}",
    );

    {
        let _phase = TestPhase::new("watcher-shutdown-including-backend-drop");
        watcher.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dependency_registration_after_sync_does_not_downgrade_recursion() {
    // Reverse order of the upgrade test: the root is synced FIRST, then a
    // dependency file directly inside it is registered. notify backends
    // replace a re-watched path's mode, so without the guarded watcher the
    // NonRecursive dependency-parent registration would strip deep delivery
    // from the active synced root.
    let (_tmp, ws, project) = workspace();
    let sib_lib = ws.join("sib/lib");
    std::fs::create_dir_all(sib_lib.join("deep")).expect("sibling lib dirs");
    let dependency = sib_lib.join("helper.ts");
    std::fs::write(&dependency, "export const marker = 'one';\n").expect("seed dep");

    let (mut watcher, mut rx) = start_watcher(&project);
    assert_eq!(
        {
            let _phase = TestPhase::new("sync_recursive_dir_watches");
            watcher.sync_recursive_dir_watches([&sib_lib], SKIPS)
        },
        vec![sib_lib.clone()]
    );
    sentinel_round_trip(&mut rx, &sib_lib.join("deep"), "recursive-live").await;

    // The dependency registration must not disturb the recursive watch.
    {
        let _phase = TestPhase::new("watch_additional_files");
        watcher.watch_additional_files([&dependency])
    };
    sentinel_round_trip(&mut rx, &sib_lib.join("deep"), "still-recursive").await;
    drain_batch_tail(&mut rx).await;

    // And the recorded dependency ownership still drives the retire path:
    // direct children keep delivering, recursion stops.
    let retired = {
        let _phase = TestPhase::new("sync_recursive_dir_watches");
        watcher.sync_recursive_dir_watches(std::iter::empty::<&Path>(), SKIPS)
    };
    assert!(
        retired.is_empty(),
        "retiring reports nothing, got {retired:?}"
    );
    sentinel_round_trip(&mut rx, &sib_lib, "dep-live").await;
    std::fs::write(sib_lib.join("deep/gone.ts"), b"deep").expect("write deep post-retire");
    let mut seen = sentinel_round_trip(&mut rx, &sib_lib, "after-doubt").await;
    seen.extend(drain_batch_tail(&mut rx).await);
    assert_no_strict_descendants(&seen, &sib_lib.join("deep"), "retired recursion");

    {
        let _phase = TestPhase::new("watcher-shutdown-including-backend-drop");
        watcher.shutdown().await;
    }
}

/// Like [`sentinel_round_trip`], but matches the sentinel by FILE NAME
/// instead of directory prefix. Needed by the symlink-alias repair tests
/// below: delivery SPELLING for a symlink-registered watch differs by
/// backend — notify's inotify backend joins the as-given watch spelling,
/// while its FSEvents backend delivers canonicalized paths — so pinning
/// either spelling here would deadlock the round trip on the other
/// platform. `sentinel_write_dir` may be any spelling of the watched dir
/// (same inode either way).
#[cfg(unix)]
async fn sentinel_round_trip_any_spelling(
    rx: &mut mpsc::Receiver<Change>,
    sentinel_write_dir: &Path,
    label: &str,
) -> Vec<Change> {
    let _phase = TestPhase::new(format!("sentinel-any-spelling:{label}"));
    let mut seen = Vec::new();
    let marker = format!("sentinel-{label}-");
    let res = watcher_live_handshake(
        HandshakeOpts::new(ROUND_TRIP_DEADLINE),
        |idx| {
            std::fs::write(
                sentinel_write_dir.join(format!("sentinel-{label}-{idx}.txt")),
                b"sentinel",
            )
            .expect("write sentinel file");
        },
        || {
            for _ in 0..256 {
                match rx.try_recv() {
                    Ok(change) => {
                        let hit = change
                            .path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(|name| name.starts_with(&marker));
                        seen.push(change);
                        if hit {
                            return true;
                        }
                    }
                    Err(_) => return false,
                }
            }
            false
        },
    )
    .await;
    assert!(
        res.live,
        "sentinel written into {sentinel_write_dir:?} never delivered ({label}); \
         collected so far: {seen:#?}",
    );
    seen
}

/// Issue #1843 site (c): a dependency parent registered through a
/// symlink-aliased spelling is re-registered at most ONCE — under its
/// registration spelling — when a covering synced root retires.
///
/// What each platform can observe (probed against notify 8.2.0):
///
/// - The `watch()` CALL LOG is the cross-platform pin: the pre-fix
///   per-alias repair issued one call per spelling of the same directory.
/// - inotify additionally FLIPS the delivered-path spelling: both
///   spellings resolve to one inode and share a watch descriptor, and the
///   last `watch()` wins the backend's wd→path map. The spelling
///   assertions below pin that half, gated to Linux — on FSEvents
///   delivery is always canonical-spelled and per-alias duplicate
///   registrations coalesce invisibly (the backend keys `recursive_info`
///   by canonicalized path and delivers each raw event at most once), so
///   no delivery-level assertion can catch the duplicate there.
///
/// Red-first (recorded 2026-07-22, macOS/FSEvents): with the repair loops
/// temporarily reverted to iterate the alias sets — swap the dependency
/// loop back to the `watched_dependency_dirs` snapshot and the boot loop
/// back to `watched_recursive_roots`, the pre-#1843 shape (see this
/// commit's diff of `sync_recursive_dir_watches`) — this test failed with:
/// `dependency parent must be re-watched exactly once, got [(".../aa/lib",
/// false), (".../zz/lib", false)]`.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retired_root_repair_rewatches_symlink_aliased_dependency_parent_once() {
    let (_tmp, ws, project) = workspace();
    let zz = ws.join("zz");
    std::fs::create_dir_all(zz.join("lib")).expect("physical dirs");
    let aa = ws.join("aa");
    std::os::unix::fs::symlink(&zz, &aa).expect("symlink alias");
    // Claimed through the symlink spelling: the alias set has two members
    // (`aa/lib` as-given + `zz/lib` canonical) while exactly one
    // `notify.watch()` was issued.
    let dep_parent = aa.join("lib");
    let dependency = dep_parent.join("helper.ts");
    std::fs::write(&dependency, "export const marker = 'one';\n").expect("seed dep");

    let (mut watcher, mut rx) = start_watcher(&project);
    assert_eq!(
        {
            let _phase = TestPhase::new("watch_additional_files");
            watcher.watch_additional_files([&dependency])
        },
        vec![dep_parent.clone()]
    );
    assert_eq!(
        {
            let _phase = TestPhase::new("sync_recursive_dir_watches");
            watcher.sync_recursive_dir_watches([&aa], SKIPS)
        },
        vec![aa.clone()]
    );
    sentinel_round_trip_any_spelling(&mut rx, &zz.join("lib"), "synced-live").await;
    drain_batch_tail(&mut rx).await;

    // Retire the covering root with the call log armed: the collateral
    // repair scan re-registers the nested dependency parent.
    watcher.enable_watch_call_log();
    assert!({
        let _phase = TestPhase::new("sync_recursive_dir_watches");
        watcher.sync_recursive_dir_watches(std::iter::empty::<&Path>(), SKIPS)
    }
    .is_empty());
    let repair_calls = watcher.take_watch_call_log();
    let dep_rewatches: Vec<_> = repair_calls
        .iter()
        .filter(|(path, _)| path.canonicalize().ok() == Some(zz.join("lib")))
        .collect();
    assert_eq!(
        dep_rewatches.len(),
        1,
        "dependency parent must be re-watched exactly once, got {repair_calls:#?}",
    );
    assert_eq!(
        dep_rewatches[0],
        &(dep_parent.clone(), false),
        "the re-watch must reuse the registration spelling, non-recursively",
    );

    // Delivery window: doubted write → sentinel round trip → batch tail.
    std::fs::write(zz.join("lib/edited.ts"), b"post-retire edit").expect("write post-retire");
    let mut seen = sentinel_round_trip_any_spelling(&mut rx, &zz.join("lib"), "after-retire").await;
    seen.extend(drain_batch_tail(&mut rx).await);

    // The edit is delivered on the repaired dependency-parent watch.
    assert!(
        seen.iter()
            .any(|c| c.path.file_name().is_some_and(|n| n == "edited.ts")),
        "post-retire edit must be delivered, got {seen:#?}",
    );
    // inotify only (see the header comment): delivery keeps the
    // registration (project) spelling — the pre-fix per-alias repair
    // flipped the shared watch descriptor's spelling to the physical
    // alias. On FSEvents delivery is canonical-spelled even when correct,
    // so these would be false failures there.
    #[cfg(target_os = "linux")]
    {
        assert_none_under(&seen, &zz, "symlink-aliased dependency parent repair");
        assert!(
            seen.iter().any(|c| c.path == dep_parent.join("edited.ts")),
            "the edit must be delivered under the registration spelling, got {seen:#?}",
        );
    }

    {
        let _phase = TestPhase::new("watcher-shutdown-including-backend-drop");
        watcher.shutdown().await;
    }
}

/// Issue #1843 site (b): a BOOT root nested under a retired synced root is
/// re-registered at most ONCE — under its boot registration spelling — by
/// the collateral repair scan (which previously had no coverage at all).
/// Platform observability and the Linux gating rationale are identical to
/// [`retired_root_repair_rewatches_symlink_aliased_dependency_parent_once`].
///
/// Red-first (recorded 2026-07-22, macOS/FSEvents): with the repair loops
/// temporarily reverted to the pre-#1843 per-alias shape (same revert
/// procedure as the dependency-parent test above), this test failed with:
/// `boot root must be re-watched exactly once, got [(".../aa/pages",
/// true), (".../zz/pages", true)]`.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retired_root_repair_rewatches_symlink_aliased_boot_root_once() {
    let (_tmp, ws, project) = workspace();
    let zz = ws.join("zz");
    std::fs::create_dir_all(zz.join("pages")).expect("physical dirs");
    let aa = ws.join("aa");
    std::os::unix::fs::symlink(&zz, &aa).expect("symlink alias");
    // Boot-registered through the symlink spelling via the extras path.
    let boot_extra = aa.join("pages");

    let (mut watcher, mut rx) = Watcher::start_with_extras(
        &project,
        std::iter::once("pages"),
        [boot_extra.clone()],
        DEBOUNCE,
    )
    .expect("watcher start");

    assert_eq!(
        {
            let _phase = TestPhase::new("sync_recursive_dir_watches");
            watcher.sync_recursive_dir_watches([&aa], SKIPS)
        },
        vec![aa.clone()]
    );
    sentinel_round_trip_any_spelling(&mut rx, &zz.join("pages"), "synced-live").await;
    drain_batch_tail(&mut rx).await;

    watcher.enable_watch_call_log();
    assert!({
        let _phase = TestPhase::new("sync_recursive_dir_watches");
        watcher.sync_recursive_dir_watches(std::iter::empty::<&Path>(), SKIPS)
    }
    .is_empty());
    let repair_calls = watcher.take_watch_call_log();
    let boot_rewatches: Vec<_> = repair_calls
        .iter()
        .filter(|(path, _)| path.canonicalize().ok() == Some(zz.join("pages")))
        .collect();
    assert_eq!(
        boot_rewatches.len(),
        1,
        "boot root must be re-watched exactly once, got {repair_calls:#?}",
    );
    assert_eq!(
        boot_rewatches[0],
        &(boot_extra.clone(), true),
        "the re-watch must reuse the boot registration spelling, recursively",
    );

    // Delivery window: boot coverage must survive the retirement.
    std::fs::write(zz.join("pages/edited.md"), b"post-retire edit").expect("write post-retire");
    let mut seen =
        sentinel_round_trip_any_spelling(&mut rx, &zz.join("pages"), "after-retire").await;
    seen.extend(drain_batch_tail(&mut rx).await);
    assert!(
        seen.iter()
            .any(|c| c.path.file_name().is_some_and(|n| n == "edited.md")),
        "post-retire boot-root edit must be delivered, got {seen:#?}",
    );
    #[cfg(target_os = "linux")]
    {
        assert_none_under(&seen, &zz, "symlink-aliased boot root repair");
        assert!(
            seen.iter().any(|c| c.path == boot_extra.join("edited.md")),
            "the edit must be delivered under the boot registration spelling, got {seen:#?}",
        );
    }

    {
        let _phase = TestPhase::new("watcher-shutdown-including-backend-drop");
        watcher.shutdown().await;
    }
}

/// Issue #1843, codex-review finding: when ONE physical boot directory was
/// boot-registered under SEVERAL spellings, the repair's single re-watch
/// must replay the LAST-registered spelling — on inotify the most recent
/// registration controls the shared watch descriptor's delivered-path
/// spelling, so re-watching an earlier (or lexicographically first)
/// spelling would silently flip delivery after a covering root retires.
/// The extras below register `aa/pages` THEN `zz/pages`: the last
/// registration (`zz/pages`) must win, while `aa/pages` sorts first both
/// lexicographically and in registration order — discriminating against
/// map-ordered and first-registered-wins implementations alike.
///
/// Red-first (recorded 2026-07-22, macOS/FSEvents): with the repair's
/// boot loop iterating in forward registration order (drop the `.rev()` in
/// `sync_recursive_dir_watches`), this test failed with `the re-watch must
/// replay the LAST-registered boot spelling, got ("…/aa/pages", true)`.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn duplicate_spelling_boot_roots_repair_to_the_last_registered_spelling() {
    let (_tmp, ws, project) = workspace();
    let zz = ws.join("zz");
    std::fs::create_dir_all(zz.join("pages")).expect("physical dirs");
    let aa = ws.join("aa");
    std::os::unix::fs::symlink(&zz, &aa).expect("symlink alias");

    let (mut watcher, mut rx) = Watcher::start_with_extras(
        &project,
        std::iter::once("pages"),
        [aa.join("pages"), zz.join("pages")],
        DEBOUNCE,
    )
    .expect("watcher start");

    assert_eq!(
        {
            let _phase = TestPhase::new("sync_recursive_dir_watches");
            watcher.sync_recursive_dir_watches([&aa], SKIPS)
        },
        vec![aa.clone()]
    );
    sentinel_round_trip_any_spelling(&mut rx, &zz.join("pages"), "synced-live").await;
    drain_batch_tail(&mut rx).await;

    watcher.enable_watch_call_log();
    assert!({
        let _phase = TestPhase::new("sync_recursive_dir_watches");
        watcher.sync_recursive_dir_watches(std::iter::empty::<&Path>(), SKIPS)
    }
    .is_empty());
    let repair_calls = watcher.take_watch_call_log();
    let boot_rewatches: Vec<_> = repair_calls
        .iter()
        .filter(|(path, _)| path.canonicalize().ok() == Some(zz.join("pages")))
        .collect();
    assert_eq!(
        boot_rewatches.len(),
        1,
        "the duplicate-spelling boot dir must be re-watched exactly once, got {repair_calls:#?}",
    );
    assert_eq!(
        boot_rewatches[0],
        &(zz.join("pages"), true),
        "the re-watch must replay the LAST-registered boot spelling",
    );

    // Boot coverage stays live after the retirement.
    sentinel_round_trip_any_spelling(&mut rx, &zz.join("pages"), "after-retire").await;

    {
        let _phase = TestPhase::new("watcher-shutdown-including-backend-drop");
        watcher.shutdown().await;
    }
}

/// Alias-boundary pin for the second issue #1799 fix (previously unpinned;
/// issue #1843 verification note): a dependency dir that IS the retired
/// root under a DIFFERENT spelling must not resurrect the just-retired
/// root from the dependency repair loop. Its dependency coverage is
/// restored by the downgrade branch alone — exactly one non-recursive
/// `watch()` reaches the retired directory's identity — so direct
/// children keep delivering while recursion stays gone.
///
/// Red-first (recorded 2026-07-22, macOS/FSEvents): with the dependency
/// repair loop's exclusion reverted to LITERAL-SPELLING comparison against
/// the retired root only (the pre-#1799-review `dep != root` shape), the
/// call-log assertion failed with `only the downgrade restore may
/// re-watch, got [(".../aa/lib", false), (".../zz/lib", false)]` — the
/// physical spelling resurrected the root beside the restore.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dependency_dir_spelled_as_retired_root_alias_does_not_resurrect_it() {
    let (_tmp, ws, project) = workspace();
    let zz = ws.join("zz");
    std::fs::create_dir_all(zz.join("lib/deep")).expect("physical dirs");
    let aa = ws.join("aa");
    std::os::unix::fs::symlink(&zz, &aa).expect("symlink alias");
    // The dependency is claimed under the PHYSICAL spelling...
    let dependency = zz.join("lib/helper.ts");
    std::fs::write(&dependency, "export const marker = 'one';\n").expect("seed dep");

    let (mut watcher, mut rx) = start_watcher(&project);
    assert_eq!(
        {
            let _phase = TestPhase::new("watch_additional_files");
            watcher.watch_additional_files([&dependency])
        },
        vec![zz.join("lib")]
    );
    // ...while the synced root covers the SAME dir through the symlink
    // spelling.
    assert_eq!(
        {
            let _phase = TestPhase::new("sync_recursive_dir_watches");
            watcher.sync_recursive_dir_watches([aa.join("lib")], SKIPS)
        },
        vec![aa.join("lib")]
    );
    sentinel_round_trip_any_spelling(&mut rx, &zz.join("lib/deep"), "synced-live").await;
    drain_batch_tail(&mut rx).await;

    watcher.enable_watch_call_log();
    assert!({
        let _phase = TestPhase::new("sync_recursive_dir_watches");
        watcher.sync_recursive_dir_watches(std::iter::empty::<&Path>(), SKIPS)
    }
    .is_empty());
    let repair_calls = watcher.take_watch_call_log();
    assert_eq!(
        repair_calls.len(),
        1,
        "only the downgrade restore may re-watch, got {repair_calls:#?}",
    );
    assert!(
        !repair_calls[0].1,
        "the restore must be non-recursive, got {repair_calls:#?}",
    );

    // Direct children keep delivering (the dependency consumer's coverage)...
    sentinel_round_trip_any_spelling(&mut rx, &zz.join("lib"), "post-retire-live").await;
    // ...and recursion is gone.
    std::fs::write(zz.join("lib/deep/gone.ts"), b"deep").expect("write deep post-retire");
    let mut seen = sentinel_round_trip_any_spelling(&mut rx, &zz.join("lib"), "after-doubt").await;
    seen.extend(drain_batch_tail(&mut rx).await);
    assert!(
        !seen
            .iter()
            .any(|c| c.path.file_name().is_some_and(|n| n == "gone.ts")),
        "retired recursion must not deliver, got {seen:#?}",
    );

    {
        let _phase = TestPhase::new("watcher-shutdown-including-backend-drop");
        watcher.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn symlinked_descendant_and_physical_ancestor_collapse_to_one() {
    // Order-independence of the overlap reduction: a symlink-spelled
    // descendant can sort BEFORE its physical ancestor by raw path, so the
    // reduction ranks by canonical path instead. `alink/sub` canonicalizes
    // under `zreal`, which must win as the single outermost registration.
    let (_tmp, ws, project) = workspace();
    let zreal = ws.join("zreal");
    std::fs::create_dir_all(zreal.join("sub/deep")).expect("physical dirs");
    let alink = ws.join("alink");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&zreal, &alink).expect("symlink alias");
    #[cfg(not(unix))]
    {
        // No symlink primitive to exercise on this platform; the canonical
        // ranking still holds trivially.
        std::fs::create_dir_all(&alink).expect("plain dir");
    }
    let linked_sub = alink.join("sub");

    let (mut watcher, mut rx) = start_watcher(&project);
    let newly = {
        let _phase = TestPhase::new("sync_recursive_dir_watches");
        watcher.sync_recursive_dir_watches([linked_sub.clone(), zreal.clone()], SKIPS)
    };
    assert_eq!(
        newly,
        vec![zreal.clone()],
        "the physical ancestor must be the single registration"
    );
    let again = {
        let _phase = TestPhase::new("sync_recursive_dir_watches");
        watcher.sync_recursive_dir_watches([linked_sub, zreal.clone()], SKIPS)
    };
    assert!(
        again.is_empty(),
        "repeat sync must be a no-op, got {again:?}"
    );

    sentinel_round_trip(&mut rx, &zreal.join("sub/deep"), "live").await;

    {
        let _phase = TestPhase::new("watcher-shutdown-including-backend-drop");
        watcher.shutdown().await;
    }
}

#[tokio::test]
async fn batch_tail_collects_all_events_before_quiet() {
    let (tx, mut rx) = mpsc::channel(4);
    for name in ["first", "last"] {
        tx.send(Change::new(
            PathBuf::from(name),
            zfb_watcher::ChangeKind::Created,
        ))
        .await
        .unwrap();
    }
    let tail = drain_tail(&mut rx, Duration::from_millis(10), Duration::from_secs(1)).await;
    assert_eq!(
        tail.iter().map(|c| c.path.clone()).collect::<Vec<_>>(),
        vec![PathBuf::from("first"), PathBuf::from("last")]
    );
}

#[tokio::test]
#[should_panic(expected = "watcher channel closed while draining batch tail")]
async fn batch_tail_closed_channel_is_not_quiet_proof() {
    let (tx, mut rx) = mpsc::channel(1);
    drop(tx);
    drain_tail(&mut rx, Duration::from_millis(10), Duration::from_secs(1)).await;
}

#[tokio::test]
async fn batch_tail_continuous_traffic_fails_within_absolute_budget() {
    let (tx, mut rx) = mpsc::channel(1);
    let producer = tokio::spawn(async move {
        while tx
            .send(Change::new(
                PathBuf::from("noisy"),
                zfb_watcher::ChangeKind::Modified,
            ))
            .await
            .is_ok()
        {}
    });
    let drain = tokio::spawn(async move {
        drain_tail(
            &mut rx,
            Duration::from_millis(50),
            Duration::from_millis(100),
        )
        .await
    });
    let result = tokio::time::timeout(Duration::from_secs(2), drain).await;
    producer.abort();
    let failure = result
        .expect("drain must not reset its absolute budget")
        .expect_err("continuous traffic must fail, not prove absence");
    assert!(failure.is_panic());
}

#[tokio::test]
#[should_panic(expected = "budget")]
async fn batch_tail_late_quiet_is_not_absence_proof() {
    let (_tx, mut rx) = mpsc::channel(1);
    tokio::join!(
        drain_tail(
            &mut rx,
            Duration::from_millis(10),
            Duration::from_millis(20)
        ),
        async {
            std::thread::sleep(Duration::from_millis(40));
        }
    );
}

#[tokio::test]
async fn sentinel_rejects_queued_events_from_an_earlier_phase() {
    let tmp = tempdir().unwrap();
    let (tx, mut rx) = mpsc::channel(2);
    for name in ["sentinel-old-0.txt", "sentinel-current-0.txt"] {
        tx.send(Change::new(
            tmp.path().join(name),
            zfb_watcher::ChangeKind::Created,
        ))
        .await
        .unwrap();
    }
    let seen = sentinel_round_trip(&mut rx, tmp.path(), "current").await;
    assert_eq!(
        seen.len(),
        2,
        "old-phase traffic cannot satisfy the current sentinel"
    );
    assert_eq!(
        seen.last().unwrap().path,
        tmp.path().join("sentinel-current-0.txt")
    );
}

// Deterministic oracle for the non-recursive absence predicate (#4765):
// the direct-child directory is allowed, anything strictly below it is
// forbidden, and near-name siblings are never mistaken for descendants.

fn change_at(path: PathBuf) -> Change {
    Change::new(path, zfb_watcher::ChangeKind::Created)
}

#[test]
fn strict_descendant_oracle_partitions_paths() {
    let lib = Path::new("/ws/sib/lib");
    let deep = lib.join("deep");
    assert!(!is_strict_descendant(&deep, &deep), "the dir itself");
    assert!(is_strict_descendant(&deep.join("inner.ts"), &deep));
    assert!(is_strict_descendant(&deep.join("a/b/c.ts"), &deep));
    assert!(!is_strict_descendant(&lib.join("deep-other"), &deep));
    assert!(!is_strict_descendant(
        &lib.join("deep-other/inner.ts"),
        &deep
    ));
    assert!(!is_strict_descendant(&lib.join("deepx/inner.ts"), &deep));
    assert!(!is_strict_descendant(&lib.join("helper.ts"), &deep));
    assert!(!is_strict_descendant(lib, &deep), "the watched parent");
}

#[test]
fn strict_descendant_assertion_allows_the_direct_child_dir_event() {
    let deep = PathBuf::from("/ws/sib/lib/deep");
    let lib = PathBuf::from("/ws/sib/lib");
    assert_no_strict_descendants(
        &[
            change_at(deep.clone()),
            change_at(lib.join("sentinel-pre-upgrade-0.txt")),
            change_at(lib.join("deep-other/inner.ts")),
        ],
        &deep,
        "oracle",
    );
}

#[test]
#[should_panic(expected = "nothing strictly below")]
fn strict_descendant_assertion_rejects_deep_file_beside_the_allowed_dir_event() {
    let deep = PathBuf::from("/ws/sib/lib/deep");
    assert_no_strict_descendants(
        &[change_at(deep.clone()), change_at(deep.join("inner.ts"))],
        &deep,
        "oracle",
    );
}

#[test]
#[should_panic(expected = "nothing strictly below")]
fn strict_descendant_assertion_rejects_nested_descendant() {
    let deep = PathBuf::from("/ws/sib/lib/deep");
    assert_no_strict_descendants(&[change_at(deep.join("x/y.ts"))], &deep, "oracle");
}

#[test]
#[should_panic(expected = "nothing under")]
fn none_under_still_rejects_the_skip_dir_itself() {
    let dist = PathBuf::from("/ws/sib/dist");
    assert_none_under(&[change_at(dist.clone())], &dist, "oracle");
}

#[test]
fn none_under_ignores_near_name_siblings() {
    let dist = PathBuf::from("/ws/sib/dist");
    assert_none_under(
        &[change_at(PathBuf::from("/ws/sib/distress/a.css"))],
        &dist,
        "oracle",
    );
}

#[cfg(target_os = "linux")]
async fn wait_for_change_at(rx: &mut mpsc::Receiver<Change>, path: &Path, label: &str) {
    let _phase = TestPhase::new(format!("wait:{label}"));
    let deadline = tokio::time::Instant::now() + ROUND_TRIP_DEADLINE;
    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(change)) if change.path == path => return,
            Ok(Some(_)) => {}
            Ok(None) => panic!("watcher channel closed waiting for {path:?} ({label})"),
            Err(_) => panic!("no change at {path:?} within {ROUND_TRIP_DEADLINE:?} ({label})"),
        }
    }
}

/// Issue #4894 review — a synced root deleted and recreated (or swapped in
/// by a rename) between two syncs keeps its path but not its inode. The
/// next sync must re-arm it and report it as newly watched, or inotify
/// never delivers edits inside the replacement directory again. Linux-only:
/// it pins inotify's per-inode watch semantics and waits on the root's own
/// removal event.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replaced_synced_root_is_rearmed_by_the_next_sync() {
    let (_tmp, ws, project) = workspace();
    let root = ws.join("gen");
    std::fs::create_dir_all(root.join("nested")).expect("root dirs");

    let (mut watcher, mut rx) = start_watcher(&project);
    assert_eq!(
        watcher.sync_recursive_dir_watches([&root], SKIPS),
        vec![root.clone()]
    );
    sentinel_round_trip(&mut rx, &root, "before-replace").await;

    // Delete + recreate with no sync in between. The root's own removal is
    // received first so the third sync below has no late event left to
    // flag the root again. The dev loop usually has this ordering too, but
    // not always (a forced flush of a large batch can sync mid-deletion);
    // a late flag only costs one more re-arm.
    std::fs::remove_dir_all(&root).expect("remove root");
    wait_for_change_at(&mut rx, &root, "root-removed").await;
    std::fs::create_dir_all(root.join("nested")).expect("recreate root");
    assert_eq!(
        watcher.sync_recursive_dir_watches([&root], SKIPS),
        vec![root.clone()],
        "a recreated root must be re-armed and reported"
    );
    sentinel_round_trip(&mut rx, &root.join("nested"), "after-recreate").await;
    assert!(
        watcher
            .sync_recursive_dir_watches([&root], SKIPS)
            .is_empty(),
        "an unchanged root is not re-armed again"
    );

    // Atomic swap: `mv gen.new gen` after removing the old directory.
    let staged = ws.join("gen.new");
    std::fs::create_dir_all(staged.join("nested")).expect("staged root");
    std::fs::remove_dir_all(&root).expect("remove root again");
    wait_for_change_at(&mut rx, &root, "root-removed-again").await;
    std::fs::rename(&staged, &root).expect("swap root in");
    assert_eq!(
        watcher.sync_recursive_dir_watches([&root], SKIPS),
        vec![root.clone()],
        "a swapped-in root must be re-armed and reported"
    );
    sentinel_round_trip(&mut rx, &root.join("nested"), "after-swap").await;

    watcher.shutdown().await;
}

/// Issue #4894 review — below an unfiltered (plugin) root, a CSS root
/// nested inside it keeps its own skip names, while skip-named dirs covered
/// only by the plugin root stay deliverable.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn css_root_nested_under_unfiltered_root_keeps_its_skip_names() {
    let (_tmp, ws, project) = workspace();
    let plugin_root = ws.join("data");
    let css_root = plugin_root.join("styles");
    let css_skip = css_root.join("node_modules");
    let plugin_skip = plugin_root.join("node_modules");
    std::fs::create_dir_all(css_skip.join("pkg")).expect("css skip dir");
    std::fs::create_dir_all(plugin_skip.join("pkg")).expect("plugin skip dir");

    let (mut watcher, mut rx) = start_watcher(&project);
    watcher.set_recursive_dir_unfiltered_roots([&plugin_root]);
    assert_eq!(
        watcher.sync_recursive_dir_watches([&plugin_root, &css_root], SKIPS),
        vec![plugin_root.clone()],
        "the nested CSS root collapses into the plugin registration"
    );
    sentinel_round_trip(&mut rx, &css_root, "live").await;

    std::fs::write(css_skip.join("pkg/index.css"), b"x").expect("write css skip");
    let plugin_file = plugin_skip.join("pkg/data.json");
    std::fs::write(&plugin_file, b"{}").expect("write plugin skip");

    let mut seen = sentinel_round_trip(&mut rx, &css_root, "after-doubt").await;
    seen.extend(drain_batch_tail(&mut rx).await);
    assert_none_under(&seen, &css_skip, "the CSS root's own skip dir");
    if !seen.iter().any(|change| change.path == plugin_file) {
        sentinel_round_trip(&mut rx, &plugin_skip.join("pkg"), "plugin-skip-live").await;
    }

    watcher.shutdown().await;
}

/// Issue #4894 re-review — `mv gen gen.old && mv gen.new gen` keeps the old
/// directory alive. After the re-arm, edits under `gen.old` must not surface
/// as `gen/` paths, and deleting `gen.old` must neither report removals of
/// live `gen/` files nor tear down the new watch.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn swapped_root_with_old_directory_kept_is_rearmed_cleanly() {
    let (_tmp, ws, project) = workspace();
    let root = ws.join("gen");
    std::fs::create_dir_all(root.join("nested")).expect("root dirs");
    std::fs::write(root.join("nested/live.txt"), b"old").expect("old file");

    let (mut watcher, mut rx) = start_watcher(&project);
    assert_eq!(
        watcher.sync_recursive_dir_watches([&root], SKIPS),
        vec![root.clone()]
    );
    sentinel_round_trip(&mut rx, &root, "before-swap").await;

    let old = ws.join("gen.old");
    let staged = ws.join("gen.new");
    std::fs::create_dir_all(staged.join("nested")).expect("staged root");
    std::fs::write(staged.join("nested/live.txt"), b"new").expect("new file");
    std::fs::rename(&root, &old).expect("move old root away");
    std::fs::rename(&staged, &root).expect("swap new root in");
    assert_eq!(
        watcher.sync_recursive_dir_watches([&root], SKIPS),
        vec![root.clone()],
        "the swapped-in root must be re-armed"
    );
    let mut seen = sentinel_round_trip(&mut rx, &root.join("nested"), "after-swap").await;

    // Doubted traffic in the old directory, then its removal.
    std::fs::write(old.join("nested/live.txt"), b"edited-old").expect("edit old");
    std::fs::write(old.join("nested/stray.txt"), b"x").expect("new old file");
    std::fs::remove_dir_all(&old).expect("remove old root");

    seen.extend(sentinel_round_trip(&mut rx, &root.join("nested"), "after-old-removal").await);
    seen.extend(drain_batch_tail(&mut rx).await);
    for change in &seen {
        assert_ne!(
            change.path,
            root.join("nested/stray.txt"),
            "an edit under gen.old surfaced as a gen/ path: {seen:#?}"
        );
        assert!(
            !(change.path == root.join("nested/live.txt")
                && change.kind == zfb_watcher::ChangeKind::Removed),
            "deleting gen.old reported a live gen/ file as removed: {seen:#?}"
        );
    }
    assert!(
        watcher
            .sync_recursive_dir_watches([&root], SKIPS)
            .is_empty(),
        "nothing left to re-arm"
    );
    // The new watch survived the old directory's deletion.
    sentinel_round_trip(&mut rx, &root.join("nested"), "still-live").await;

    watcher.shutdown().await;
}

/// Issue #4894 re-review — re-arming a replaced root unwatches it first,
/// which on inotify also drops registrations nested under it; a boot root
/// inside the replaced root is re-registered like after a retirement.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rearm_of_replaced_root_repairs_nested_boot_root() {
    let (_tmp, ws, project) = workspace();
    let (mut watcher, mut rx) = start_watcher(&project);
    assert_eq!(
        watcher.sync_recursive_dir_watches([&project], SKIPS),
        vec![project.clone()]
    );
    sentinel_round_trip(&mut rx, &project.join("pages"), "before-swap").await;

    let staged = ws.join("app.new");
    std::fs::create_dir_all(staged.join("pages")).expect("staged project");
    std::fs::rename(&project, ws.join("app.old")).expect("move project away");
    std::fs::rename(&staged, &project).expect("swap project in");
    watcher.enable_watch_call_log();
    assert_eq!(
        watcher.sync_recursive_dir_watches([&project], SKIPS),
        vec![project.clone()]
    );
    let calls = watcher.take_watch_call_log();
    assert!(calls.contains(&(project.clone(), true)), "{calls:?}");
    assert!(
        calls.contains(&(project.join("pages"), true)),
        "the nested boot root must be re-registered: {calls:?}"
    );
    sentinel_round_trip(&mut rx, &project.join("pages"), "after-swap").await;

    watcher.shutdown().await;
}
