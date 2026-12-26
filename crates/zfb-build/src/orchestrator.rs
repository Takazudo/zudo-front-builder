//! [`BuildOrchestrator`] — the long-running glue that drives the dev loop.
//!
//! The orchestrator owns:
//!
//! - the [`zfb_watcher::Watcher`] handle (started on `run`),
//! - the [`zfb_graph::DependencyGraph`] (shared via `Arc<Mutex<…>>` so
//!   the resolver can update it from outside the orchestrator if needed),
//! - the [`crate::AssetPipeline`] implementation, and
//! - the [`crate::policy::GranularityPolicy`].
//!
//! ## Lifecycle
//!
//! 1. The bin crate (Epic 7) constructs an orchestrator with a
//!    [`OrchestratorConfig`], the graph, the asset pipeline, and a
//!    [`crate::pipeline::BuildContext`].
//! 2. It calls [`BuildOrchestrator::run`] on a tokio runtime.
//! 3. The orchestrator spawns a [`zfb_watcher::Watcher`] over the
//!    project's source roots, then loops on its `Change` receiver.
//! 4. For each batch of changes (drained from the channel within a tick
//!    window), the orchestrator folds the changes through
//!    [`crate::policy::classify_change`] + the dep graph into a single
//!    [`crate::RebuildPlan`], hands it to the pipeline, and reports the
//!    [`crate::pipeline::BuildOutcome`] back to the caller.
//!
//! ## Single-tick API
//!
//! [`BuildOrchestrator::plan_for_changes`] is exposed publicly because
//! integration tests (and the eventual one-shot `zfb build` command)
//! want to call "given this list of changed paths, what would the plan
//! look like?" without spinning up a watcher. The dev `run` loop uses
//! the same function internally.
//!
//! ## Why not a fixed tick window?
//!
//! The watcher already debounces (default 50ms). On top of that the
//! orchestrator drains *every* `Change` already in the channel before
//! invoking the pipeline — so a fast burst of saves still produces one
//! pipeline run per natural pause. There's no extra `sleep`-based
//! coalescing inside the orchestrator; if the watcher decides "this is
//! one logical save", we treat it as one.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use tracing::{debug, info, warn};
use zfb_graph::{DependencyGraph, PageId};
use zfb_watcher::{Change, ChangeKind, WatchBackend, WatchOptions, Watcher};

use crate::pipeline::{AssetPipeline, BuildContext, BuildOutcome};
use crate::plan::{PageSelection, RebuildPlan};
use crate::policy::{
    classify_change_with_content_roots, is_css_config_path, GranularityPolicy, PathClass,
    PACKAGE_ROOT_TRAVERSED_DIR_NAMES,
};

trait DynamicWatchRegistrar: Send + 'static {
    fn watch_additional_files(&mut self, paths: BTreeSet<PathBuf>) -> Vec<PathBuf>;

    fn sync_recursive_dir_watches(
        &mut self,
        desired_roots: BTreeSet<PathBuf>,
        skip_dir_names: &[String],
    ) -> Vec<PathBuf>;

    /// Roots below which `names` stay live although they are skip names.
    fn set_recursive_dir_traversals(&mut self, _roots: BTreeSet<PathBuf>, _names: &[&str]) {}

    /// Exact-file parent watches: only events naming one of `paths`, not
    /// their siblings, are delivered from the parent watch.
    fn watch_exact_files(&mut self, _paths: BTreeSet<PathBuf>) -> Vec<PathBuf> {
        Vec::new()
    }

    /// Roots below which no skip name is suppressed.
    fn set_recursive_dir_unfiltered_roots(&mut self, _roots: BTreeSet<PathBuf>) {}

    /// Boot roots armed since start or re-armed after a replacement.
    fn refresh_boot_roots(&mut self) -> Vec<PathBuf> {
        Vec::new()
    }

    /// Every boot root, armed or not.
    fn boot_root_paths(&self) -> Vec<PathBuf> {
        Vec::new()
    }
}

impl DynamicWatchRegistrar for Watcher {
    fn watch_additional_files(&mut self, paths: BTreeSet<PathBuf>) -> Vec<PathBuf> {
        Watcher::watch_additional_files(self, paths)
    }

    fn sync_recursive_dir_watches(
        &mut self,
        desired_roots: BTreeSet<PathBuf>,
        skip_dir_names: &[String],
    ) -> Vec<PathBuf> {
        Watcher::sync_recursive_dir_watches(self, desired_roots, skip_dir_names)
    }

    fn set_recursive_dir_traversals(&mut self, roots: BTreeSet<PathBuf>, names: &[&str]) {
        Watcher::set_recursive_dir_traversals(self, roots, names)
    }

    fn watch_exact_files(&mut self, paths: BTreeSet<PathBuf>) -> Vec<PathBuf> {
        Watcher::watch_exact_files(self, paths)
    }

    fn set_recursive_dir_unfiltered_roots(&mut self, roots: BTreeSet<PathBuf>) {
        Watcher::set_recursive_dir_unfiltered_roots(self, roots)
    }

    fn refresh_boot_roots(&mut self) -> Vec<PathBuf> {
        Watcher::refresh_boot_roots(self)
    }

    fn boot_root_paths(&self) -> Vec<PathBuf> {
        Watcher::boot_root_paths(self)
    }
}

#[cfg(test)]
struct NoopDynamicWatchRegistrar;

#[cfg(test)]
impl DynamicWatchRegistrar for NoopDynamicWatchRegistrar {
    fn watch_additional_files(&mut self, _paths: BTreeSet<PathBuf>) -> Vec<PathBuf> {
        Vec::new()
    }

    fn sync_recursive_dir_watches(
        &mut self,
        _desired_roots: BTreeSet<PathBuf>,
        _skip_dir_names: &[String],
    ) -> Vec<PathBuf> {
        Vec::new()
    }
}

/// Register non-recursive parent watches for browser dependency closures
/// discovered outside the configured recursive source roots, AND reconcile
/// the CSS sibling-mirror-root recursive-directory watch set (issue #1802,
/// epic #1799) against the policy's current CSS source plan.
///
/// The parents newly watched by a call are the out-of-recursive-root
/// dependency directories that just entered the watch set — in a pnpm
/// workspace these are the sibling-package source directories backing a
/// client-script `?raw` / module-worker target the latest bundle discovered
/// (issue #1678). They become watched restart-free, on the very tick that
/// discovers them, so the edit that introduces a new sibling import is enough
/// to make subsequent sibling edits invalidate. That registration is
/// otherwise silent and asynchronous, so — behind the shared `ZFB_DEV_TIMING`
/// flag — each newly watched directory is surfaced as an observable
/// `watch-extra registered:` line. It is the deterministic signal an e2e keys
/// its "the sibling directory is now watched" wait on before editing the
/// sibling (see the deflaking recipe's Step-5 escalation).
///
/// The CSS mirror-root reconciliation (issue #1802) reuses the exact same
/// `watch-extra registered:` signal: `Watcher::sync_recursive_dir_watches`
/// (issue #1801) is called every tick with the policy's CURRENT full root
/// set (replace semantics — a root the latest CSS recompute no longer
/// claims is retired) and `css_mirror_skip_dir_names`, returning only the
/// roots genuinely newly watched this call, so an unchanged plan is a
/// cheap no-op that never re-emits the signal.
///
/// Returns the union of both newly-watched sets — every path this call
/// caused to become watched for the first time — for callers (and tests)
/// that want the signal without depending on the `ZFB_DEV_TIMING` env gate.
fn register_dynamic_dependency_watches<R: DynamicWatchRegistrar>(
    watcher: &mut R,
    project_root: &Path,
    policy: &GranularityPolicy,
    css_mirror_skip_dir_names: &[String],
) -> Vec<PathBuf> {
    let dynamic_paths = policy.dynamic_dependency_paths();
    policy
        .raw_import_invalidation
        .retain_dynamic_watch_parents(dynamic_paths.iter().cloned());
    let mut watch_paths = dynamic_paths;
    watch_paths.extend(
        policy
            .raw_import_invalidation
            .linked_package_rule_file_paths(),
    );
    // Only a file's PARENT is ever watched, and the SSR module-dependency set
    // (issue #3162) can hold thousands of files in a few directories, so
    // offer one file per parent rather than paying the watcher's per-path
    // `exists` + `canonicalize` for every sibling on every tick.
    let mut one_per_parent: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
    let mut exact = BTreeSet::new();
    let real_root = std::fs::canonicalize(project_root).ok();
    let root_or_ancestor = |dir: &Path| {
        project_root.starts_with(dir) || real_root.as_deref().is_some_and(|r| r.starts_with(dir))
    };
    for path in watch_paths {
        // A broad dependency watch on the project root or a folder above it
        // (the tsconfig/jsconfig lookup reaches `/`) would admit every
        // sibling: a log `zfb dev` writes into the project, or the temp
        // files it writes when the project sits in the temp folder, would
        // each start the next rebuild.
        if path.parent().is_some_and(root_or_ancestor) {
            exact.insert(path);
            continue;
        }
        let parent = path.parent().map(Path::to_path_buf).unwrap_or_default();
        one_per_parent.entry(parent).or_insert(path);
    }
    let mut newly_watched = watcher.watch_additional_files(one_per_parent.into_values().collect());
    // Declared package roots share the recursive watch but keep their own
    // `dist`/`node_modules` live, as the wind walk does.
    let package_roots = policy.css_package_root_paths();
    watcher.set_recursive_dir_traversals(package_roots.clone(), PACKAGE_ROOT_TRAVERSED_DIR_NAMES);
    // Issue #4894 — plugin `watchDirectories` roots join the SAME replace-
    // semantics recursive set (adding them separately would retire the CSS
    // roots), keep every skip-named subdirectory live (the CSS skip list is
    // not the plugin's declaration), and get an exact-file watch on their
    // parent so the root's own delete/recreate/rename is delivered and the
    // root is re-armed by the next call.
    let plugin_roots = policy.plugin_watch_directory_roots();
    watcher.set_recursive_dir_unfiltered_roots(plugin_roots.clone());
    exact.extend(plugin_roots.iter().cloned());
    // #5279: the real target of each followed symlink, wherever it lies in
    // the project, so an edit there reaches the link's page or entry.
    let mut link_target_dirs = BTreeSet::new();
    for (_, target) in zfb_types::links::followed_links() {
        if target.is_dir() {
            link_target_dirs.insert(target);
        } else {
            exact.insert(target);
        }
    }
    newly_watched.extend(watcher.watch_exact_files(exact));
    let mut recursive_roots = policy.css_mirror_root_paths();
    recursive_roots.extend(package_roots);
    recursive_roots.extend(plugin_roots);
    recursive_roots.extend(link_target_dirs);
    let newly_watched_dirs =
        watcher.sync_recursive_dir_watches(recursive_roots, css_mirror_skip_dir_names);
    if dev_timing_enabled() {
        for dir in newly_watched.iter().chain(newly_watched_dirs.iter()) {
            eprintln!("[zfb-timing] watch-extra registered: {}", dir.display());
        }
    }
    newly_watched.extend(newly_watched_dirs);
    newly_watched
}

/// Synthesize a `Modified` change for every file-shaped dynamic dependency
/// (islands, client-script raw/worker/sibling, plugin watch files, SSR module
/// dependencies, and the SSR bundle's page entries and content-collection
/// files — issue #3202) that was edited after its own publisher started reading and
/// that `in_scope` says the watcher may not have been covering at the time
/// (issues #3190 / #3201). Files zfb writes itself never count
/// ([`crate::policy::RawImportInvalidation::is_zfb_written`]).
///
/// A watch only reports edits made after it is armed, and each set is only
/// known once its pass has read the files. On the eager dev boot those passes
/// run before the listener binds, `ready` is printed next, and the watcher is
/// armed afterwards on the orchestrator task, so an edit saved right after
/// `ready` fell between the read and the watch: no event, and the page kept
/// its boot value until the file changed again (#3181, #3192). An edit made
/// just after a watch arms can arrive both as a real event and as a
/// synthesized change; the second tick is a harmless rebuild. Each
/// (file, mtime) is reported at most once — see
/// [`crate::policy::RawImportInvalidation::note_observed_edits`].
fn unobserved_dependency_edits(
    policy: &GranularityPolicy,
    in_scope: impl Fn(&Path) -> bool,
) -> Vec<Change> {
    policy
        .modified_since_read(in_scope)
        .into_iter()
        .map(|path| {
            if dev_timing_enabled() {
                eprintln!(
                    "[zfb-timing] watch-arm reconcile: edited before its watch: {}",
                    path.display()
                );
            }
            Change::new(path, ChangeKind::Modified)
        })
        .collect()
}

/// #5279: an edit at a followed symlink's target also counts as an edit of
/// the link, the path the page or entry is known by. zfb 10.1.0 did not
/// follow links at all.
fn with_followed_link_paths(
    mut changes: Vec<(PathBuf, ChangeKind)>,
    links: &[(PathBuf, PathBuf)],
) -> Vec<(PathBuf, ChangeKind)> {
    if links.is_empty() {
        return changes;
    }
    let mut mapped = Vec::new();
    for (path, kind) in &changes {
        for link_path in zfb_types::links::link_paths_for(path, links) {
            if !changes.iter().any(|(existing, _)| *existing == link_path) {
                mapped.push((link_path, *kind));
            }
        }
    }
    changes.extend(mapped);
    changes
}

/// R4 (#5279): a boot root that appeared or was replaced while unwatched
/// (a branch switch, a folder created after `zfb dev` started) may hold any
/// files, none of which produced an event. Each file in it is reported as
/// created, and each file the root held when last listed and no longer has
/// as removed: renaming a folder away sends no per-file removal. zfb 10.1.0
/// kept serving the old pages and never saw a collection folder created
/// after start.
#[derive(Default)]
struct BootRootFiles(BTreeMap<PathBuf, BTreeSet<PathBuf>>);

impl BootRootFiles {
    fn listing(roots: &[PathBuf]) -> Self {
        Self(
            roots
                .iter()
                .map(|root| (root.clone(), files_under(root)))
                .collect(),
        )
    }

    fn changes_in_armed(&mut self, roots: &[PathBuf]) -> Vec<Change> {
        let mut changes = Vec::new();
        for root in roots {
            let now = files_under(root);
            if let Some(before) = self.0.get(root) {
                changes.extend(
                    before
                        .difference(&now)
                        .filter(|path| !path.exists())
                        .map(|path| Change::new(path.clone(), ChangeKind::Removed)),
                );
            }
            changes.extend(
                now.iter()
                    .map(|path| Change::new(path.clone(), ChangeKind::Created)),
            );
            self.0.insert(root.clone(), now);
        }
        changes
    }
}

fn files_under(root: &Path) -> BTreeSet<PathBuf> {
    walkdir::WalkDir::new(root)
        .into_iter()
        .filter_entry(|entry| {
            entry.depth() == 0
                || !entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with('.') || name == "node_modules")
        })
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file())
        .map(walkdir::DirEntry::into_path)
        .collect()
}

/// [`unobserved_dependency_edits`] limited to the directories or files a registration
/// call just started watching: every other dependency was already covered,
/// so its edits arrived as ordinary events.
fn unobserved_edits_under(policy: &GranularityPolicy, newly_watched: &[PathBuf]) -> Vec<Change> {
    if newly_watched.is_empty() {
        return Vec::new();
    }
    unobserved_dependency_edits(policy, |path| {
        newly_watched.iter().any(|dir| path.starts_with(dir))
    })
}

/// `ZFB_DEV_TIMING` gate for the per-tick kind/narrowing trace (issue #1058).
/// Same env var and truthy parser as `bundler_timing_enabled` and
/// `crates/zfb/src/commands/dev.rs::dev_timing_enabled`, so one flag turns on
/// the whole timing story. Unset/empty/unrecognized → off (zero hot-path cost).
fn dev_timing_enabled() -> bool {
    std::env::var("ZFB_DEV_TIMING")
        .ok()
        .as_deref()
        .map(|raw| {
            let t = raw.trim();
            t.eq_ignore_ascii_case("1") || t.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false)
}

/// Inputs of a plan fold beyond its change set.
#[derive(Default)]
struct FoldOptions<'a> {
    /// Created paths whose discovery refresh was deferred (#5002). A page
    /// source among them does not take the unknown-path `All` fallback.
    deferred_creations: &'a [PathBuf],
    /// Skip the consumer's `external_invalidation` hook. Set by the #5002
    /// carry decision's separate fold, which reads only runner flags; the
    /// hook narrows page selection, so the tick's real fold consults it.
    skip_external_hook: bool,
    /// Paths the watcher reported as edited in place. Only these can skip the
    /// browser-graph refresh: a created or removed stylesheet can change how
    /// an import resolves.
    modified: &'a [PathBuf],
}

/// Comparison spelling for the `ZFB_DEV_TEST_FORCE_CREATED_FOR_PAGE_SOURCE`
/// seam. A test passes a `canonicalize`d path, which on Windows is the
/// verbatim `\\?\C:\...` form where `/` is not a separator, while the
/// watcher reports `C:\...\pages\index.tsx`; both sides drop a verbatim
/// drive prefix so `Path` equality sees the same components. Elsewhere `\\?\`
/// is an ordinary file name and the path is compared as given.
fn forced_created_match_key(path: &Path) -> PathBuf {
    if cfg!(windows) {
        if let Some(ordinary) = path.to_str().and_then(strip_verbatim_drive_prefix) {
            return PathBuf::from(ordinary);
        }
    }
    path.to_path_buf()
}

fn strip_verbatim_drive_prefix(path: &str) -> Option<&str> {
    let rest = path.strip_prefix(r"\\?\")?;
    let bytes = rest.as_bytes();
    (bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\')
        .then_some(rest)
}

/// Pure parse for `ZFB_DEV_TEST_ORCH_PANIC_ON_TICK` (issue #2100, Dev
/// Supervision epic #2099 Sub #2100 — deterministic fault-injection knobs).
/// Mirrors the tolerant boolean idiom `dev_timing_enabled` above uses: unset,
/// empty, `"0"`, or `"false"` (case-insensitive) is NOT armed; anything else
/// is armed. No `cfg(test)` gate — read in production code, inert when unset.
///
/// When armed, [`BuildOrchestrator::run_with_boot`]'s drain loop panics
/// INSIDE the `spawn_blocking` tick closure on the very next dispatched
/// tick, exercising the `std::panic::resume_unwind` re-raise path a few
/// lines below in this file — the same shape a genuine tick panic takes.
///
/// Marker lines this knob prints (exact wording; downstream e2e tests grep
/// these verbatim — keep stable):
///   armed: `"[zfb-timing] fault armed: ZFB_DEV_TEST_ORCH_PANIC_ON_TICK"`
///   fired: `"[zfb-timing] fault fired: ZFB_DEV_TEST_ORCH_PANIC_ON_TICK"`
fn orch_panic_on_tick_armed(raw: Option<&str>) -> bool {
    match raw {
        None => false,
        Some(v) => {
            let v = v.trim();
            !(v.is_empty() || v.eq_ignore_ascii_case("0") || v.eq_ignore_ascii_case("false"))
        }
    }
}

/// Pure parse for `ZFB_DEV_TEST_ORCH_STOP_MS` (issue #2100, Dev Supervision
/// epic #2099 Sub #2100). Returns `Some(ms)` when the raw value parses as a
/// non-negative integer number of milliseconds (`"0"` is a valid, armed
/// boundary value — see below); `None` when unset, empty, or unparsable
/// (inert, matching the tolerant-parse idiom of `ZFB_DEV_TEST_SLOW_*`
/// elsewhere in this codebase).
///
/// When `Some(ms)`, [`BuildOrchestrator::run_with_boot`]'s drain loop
/// returns `Ok(())` (the same silent-channel-close shape an ordinary
/// watcher-dropped-elsewhere exit takes) `ms` milliseconds after the boot
/// hook completes — NOT `ms` after `run_with_boot` was entered, and never
/// before the watcher's live handshake, so a slow boot can never make this
/// fire before the watcher is actually observing. `ms = 0` fires on the
/// very first drain-loop poll after the boot hook returns.
///
/// **Timing caveat (only checked between ticks, not preemptive):** the
/// deadline is raced against the receiver only while the loop is idle,
/// waiting for the *next* [`Change`] — see [`recv_with_stop_deadline`]. If a
/// tick is already dispatched to `spawn_blocking` when the deadline elapses,
/// the fault fires only once that tick's `spawn_blocking` future resolves,
/// not mid-flight — tokio blocking tasks cannot be safely preempted without
/// losing the orchestrator/session state the closure owns for that
/// iteration, and the elapsed-but-not-yet-observed deadline is itself
/// consistent with the "silent channel close" shape this knob emulates (an
/// ordinary channel close is likewise only ever noticed between ticks, never
/// mid-tick). A test relying on `ms` as a tight upper bound must keep the
/// fixture idle (no watched-file churn) between the boot hook completing and
/// the deadline elapsing.
///
/// Marker lines this knob prints (exact wording; downstream e2e tests grep
/// these verbatim — keep stable):
///   armed: `"[zfb-timing] fault armed: ZFB_DEV_TEST_ORCH_STOP_MS <ms>ms"`
///   fired: `"[zfb-timing] fault fired: ZFB_DEV_TEST_ORCH_STOP_MS"`
fn orch_stop_ms_decision(raw: Option<&str>) -> Option<u64> {
    match raw {
        None => None,
        Some(v) => {
            let v = v.trim();
            if v.is_empty() {
                None
            } else {
                v.parse::<u64>().ok()
            }
        }
    }
}

/// Awaits the next [`Change`] off `rx`, but — when `stop_deadline` is set —
/// races that against the deadline and returns `None` (the same shape as a
/// closed channel) the instant the deadline elapses, printing the
/// `ZFB_DEV_TEST_ORCH_STOP_MS` fired marker first. `biased` ensures an
/// already-elapsed deadline (the `ms = 0` boundary) always wins over a
/// simultaneously-ready `Change` rather than being starved by it.
///
/// `stop_file` (`ZFB_DEV_TEST_ORCH_STOP_FILE`) is the same silent stop keyed
/// to a test-owned file instead of a clock, so a process test can fire it
/// right after its liveness handshake instead of waiting out a deadline
/// sized for a slow boot. Same between-ticks caveat as the deadline.
async fn recv_with_stop_deadline(
    rx: &mut tokio::sync::mpsc::Receiver<Change>,
    stop_deadline: Option<tokio::time::Instant>,
    stop_file: Option<&Path>,
) -> Option<Change> {
    if stop_deadline.is_none() && stop_file.is_none() {
        return rx.recv().await;
    }
    let deadline = async {
        match stop_deadline {
            Some(deadline) => tokio::time::sleep_until(deadline).await,
            None => std::future::pending::<()>().await,
        }
    };
    let file = async {
        match stop_file {
            Some(path) => {
                while !path.exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
            None => std::future::pending::<()>().await,
        }
    };
    tokio::select! {
        biased;
        _ = deadline => {
            eprintln!("[zfb-timing] fault fired: ZFB_DEV_TEST_ORCH_STOP_MS");
            None
        }
        _ = file => {
            eprintln!("[zfb-timing] fault fired: ZFB_DEV_TEST_ORCH_STOP_FILE");
            None
        }
        change = rx.recv() => change,
    }
}

/// Live watch-ADD discovery hook (issue #659).
///
/// Invoked from [`BuildOrchestrator::tick_with_kinds`] /
/// [`BuildOrchestrator::run`] with a tick's structural changes
/// ([`DiscoveryChanges`]): the paths whose [`ChangeKind`] is
/// [`ChangeKind::Created`], plus `Modified` page sources absent from the
/// last successful route scan (failed-discovery recovery), and the
/// [`ChangeKind::Removed`] paths (#4985). The hook runs before the plan
/// reaches the asset pipeline, outside its tick/request exclusion, so a
/// structural rebundle here never holds request-time writes. The
/// implementation (in the `zfb dev` command layer) is responsible for the
/// "the running renderer cannot see a file created after boot" fix:
/// recompute the content snapshot, re-bundle the SSR worker, start and
/// validate a candidate host against it, and re-enumerate `paths()`.
///
/// It hands that work back in one of two shapes:
///
/// - [`DiscoveryOutcome::prepared`] (#4992, what `zfb dev` returns): nothing
///   live has changed yet. The pipeline adopts the refresh under its
///   exclusion, after the client-script and island passes, exactly like an
///   edit tick's prepared refresh (#4991). The changed route sources and the
///   vanished outputs then arrive through the adoption's
///   [`crate::RefreshOutcome`].
/// - [`DiscoveryOutcome::renderer_reloaded`]: the hook already swapped the
///   renderer in place. The plan is marked
///   [`crate::RebuildPlan::renderer_fresh`] so the pipeline skips its own
///   reload, and [`DiscoveryOutcome::pages`] /
///   [`DiscoveryOutcome::vanished_output_paths`] are folded into the plan.
///
/// Either way the tick bundles exactly once.
///
/// While a failed tick's island or client-script pass is carried and this
/// tick does not re-run every carried runner, the tick fails before any
/// adoption, so [`DiscoveryChanges::defer_refresh`] asks the hook to
/// prepare nothing (#5002). A hook that skips a relevant refresh for it
/// reports [`DiscoveryOutcome::refresh_deferred`].
///
/// Returning an empty page set (no created path mapped to a discoverable
/// page) folds into the tick as a no-op for discovery — the rest of the
/// tick's changes are still planned normally.
pub type DiscoveryHook =
    std::sync::Arc<dyn Fn(&DiscoveryChanges) -> Result<DiscoveryOutcome> + Send + Sync + 'static>;

/// The structural changes of one tick handed to a [`DiscoveryHook`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiscoveryChanges {
    /// Created paths, plus `Modified` page sources absent from the last
    /// successful route scan.
    pub created: Vec<PathBuf>,
    /// Removed paths (#4985). A hook that refreshes the renderer for them
    /// takes the rebundle out of the pipeline's exclusion window; one that
    /// ignores them leaves the pipeline's `reload_renderer` to refresh.
    pub removed: Vec<PathBuf>,
    /// Prepare no refresh for this tick (#5002). Set while a failed tick's
    /// island or client-script pass is carried and this tick's own changes
    /// do not re-run every carried runner: the tick fails at that pass,
    /// before the adoption, and would only discard the bundle and the
    /// candidate host. A hook that honours it opens no publication and
    /// reports [`DiscoveryOutcome::refresh_deferred`]; the refresh then
    /// runs on the tick whose entry pass recovers.
    pub defer_refresh: bool,
}

impl DiscoveryChanges {
    /// True when the tick has neither created nor removed paths.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.created.is_empty() && self.removed.is_empty()
    }
}

/// Opt-in external-change narrowing hook (issue #1038).
///
/// Consulted from [`BuildOrchestrator::plan_for_changes`] for every
/// **out-of-root** change — a path that does not live under
/// `project_root`, which is exactly the `extraWatchPaths` channel. The
/// orchestrator has no dependency-graph edges for out-of-root paths, so by
/// default such a change conservatively triggers `PageSelection::All`.
/// This hook lets an *informed* consumer — one that knows which external
/// path backs which page (e.g. skill file `foo.mdx` → page `/skills/foo`)
/// — narrow that to a specific subset:
///
/// - `Some(pages)` → re-render exactly those pages (folded into
///   [`PageSelection::Specific`]). An empty `Some(vec![])` narrows to "no
///   pages" — the consumer asserts this external change affects nothing
///   page-renderable.
/// - `None` → the consumer cannot map this path; fall back to the
///   conservative `PageSelection::All` rebuild (the unchanged default).
///
/// Keyed on **out-of-root**, not on [`PathClass::External`]: a watched
/// external file with a whitelisted extension (e.g. `foo.mdx`) classifies
/// as [`PathClass::Content`], never reaching the `External` arm — yet it
/// is the issue's primary use case, so it must be narrowable too.
///
/// When no hook is configured ([`OrchestratorConfig::external_invalidation`]
/// is `None`) every external change keeps the `PageSelection::All` default
/// — there is no behavior change for existing consumers. The hook only
/// ever narrows; it cannot suppress the SSR host reload, which still fires
/// for every external change regardless of the hook's verdict.
///
/// Mirrors the [`DiscoveryHook`] pattern, but is a *pure* path→pages query
/// with no side effects — so it lives in [`OrchestratorConfig`]. It is
/// invoked in a pre-pass **before** the graph mutex is locked, so a hook
/// that captures the same `Arc<Mutex<DependencyGraph>>` (to derive or
/// validate page ids) cannot deadlock the dev loop.
pub type ExternalInvalidationHook =
    std::sync::Arc<dyn Fn(&Path) -> Option<Vec<PageId>> + Send + Sync + 'static>;

/// The boxed future a [`PreTickRefreshHook`] invocation returns. Owned
/// (`'static`): the hook takes its path batch by value so the loop can
/// await the future without borrowing loop state across the await.
pub type PreTickRefreshFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'static>>;

/// What one finished watcher tick did, handed to a [`TickReportHook`].
#[derive(Debug)]
pub struct TickReport<'a> {
    /// The tick's changed paths, as the watcher delivered them.
    pub changed: &'a [PathBuf],
    /// From the batch's dispatch to the end of the tick.
    pub elapsed: Duration,
    /// `None` for a tick that turned out to be a no-op.
    pub outcome: Option<&'a BuildOutcome>,
}

/// Called after every successful watcher tick, so `zfb dev` can print one
/// line per rebuild. Not called for a failed tick.
pub type TickReportHook = Arc<dyn Fn(&TickReport<'_>) + Send + Sync>;

/// Called after every failed watcher tick with its error. Returns a short
/// summary when the caller already printed the failure, so the
/// "rebuild tick failed" line (which tests and users read as the end of a
/// failed tick) does not repeat it.
pub type TickFailureHook = Arc<dyn Fn(&anyhow::Error) -> Option<String> + Send + Sync>;

/// `message` with `project_root` (as given and canonical) removed, so a
/// failure reads `styles/global.css:1:1` rather than an absolute path.
pub fn relative_to_project(message: &str, project_root: &Path) -> String {
    let mut text = message.to_string();
    let mut roots = vec![project_root.to_path_buf()];
    if let Ok(canonical) = project_root.canonicalize() {
        if canonical != project_root {
            roots.push(canonical);
        }
    }
    let mut spelled: Vec<String> = Vec::new();
    for root in roots {
        let ordinary = zfb_types::ordinary_disk_path(&root);
        spelled.push(ordinary.to_string_lossy().into_owned());
        spelled.push(zfb_types::ordinary_posix_path_string(&ordinary));
        let root = root.to_string_lossy().into_owned();
        // Windows canonical paths carry `\\?\`; messages usually print the
        // same path without it.
        if let Some(plain) = root.strip_prefix(r"\\?\") {
            spelled.push(plain.to_string());
        }
        spelled.push(root);
    }
    spelled.sort_by_key(|root| std::cmp::Reverse(root.len()));
    for root in spelled {
        if root.is_empty() || root == "/" {
            continue;
        }
        for sep in ["/", "\\"] {
            text = text.replace(&format!("{root}{sep}"), "");
        }
        text = text.replace(&root, ".");
    }
    text
}

/// Optional async pre-tick plugin-refresh hook (issue #2169, epic #2166
/// "Plugin Watch Hook").
///
/// Consulted from [`BuildOrchestrator::run_with_boot`]'s drain loop once
/// per debounced batch, BEFORE the tick is dispatched to the blocking
/// pool — and only when at least one of the batch's paths is a registered
/// plugin virtual-module watch file
/// ([`crate::policy::RawImportInvalidation::is_plugin_watch_target`], the
/// `watchFiles` registry issue #2168 populates once at boot from #2167's
/// `addVirtualModule(..., { watchFiles })` option; see
/// `pre_tick_refresh_applies` for the exact gate). The hook receives
/// the batch's FULL changed-path set (its implementation resolves
/// ownership itself — `PluginRefreshState::refresh` in
/// `crate::plugin_refresh` ignores paths no loader watches) and is
/// AWAITED to completion before `tick_with_kinds` runs, so the tick's
/// islands / client-scripts / CSS closures — which snapshot the shared
/// `PluginVirtualModuleStore` at use time — already see the freshly
/// re-invoked loader output. The refreshed source ships in the SAME tick
/// as the watched file's change, never one tick late.
///
/// Mirrors the [`ExternalInvalidationHook`] pattern in shape (an opaque
/// `Arc` closure installed on [`OrchestratorConfig`] by the `zfb` command
/// layer, `None` = no behavior change), but differs in kind: that hook is
/// a pure path→pages query used to NARROW the plan; this one MUTATES
/// session state and never influences page selection at all. Page
/// selection for a watched path is decided in
/// [`BuildOrchestrator::plan_for_changes`] (and, for a removal, in
/// [`BuildOrchestrator::tick_with_kinds`]'s removed-path fold), which
/// marks `PageSelection::All` for every plugin watch target regardless of
/// how the path classifies — an in-root watch file under an unrecognized
/// directory classifies `Unclassified` with no dependency edge, so
/// `dirty_pages` alone would leave a prerendered consumer page stale
/// forever (issue #2181). The All fallback is the accepted first cut
/// (issue #2169); narrowing `dirty_pages` here would trade a perf bug for
/// an aggregate-page under-render (see issue #1583).
///
/// The hook is awaited directly on the orchestrator's async task (the
/// underlying plugin-host call is async — no `spawn_blocking` wrapper).
/// An `Err` is logged and the tick proceeds anyway: a failed refresh
/// leaves the store serving its last-good memo, which is exactly what the
/// tick should render (the atomicity contract of
/// `PluginRefreshState::refresh`, which reports per-loader failures via
/// its outcome rather than `Err`).
pub type PreTickRefreshHook =
    std::sync::Arc<dyn Fn(Vec<PathBuf>) -> PreTickRefreshFuture + Send + Sync + 'static>;

/// Pure gate for [`PreTickRefreshHook`] invocation: does this batch touch
/// the plugin virtual-module watch set at all? Split out of
/// [`BuildOrchestrator::run_with_boot`]'s drain loop (mirroring
/// `orch_panic_on_tick_armed` / `orch_stop_ms_decision`) so the decision
/// is unit-testable without spinning up a watcher.
///
/// Kind-agnostic on purpose: a `Removed` watched path must still trigger
/// the refresh — the owning loader's re-invocation fails (its read
/// throws), the store keeps the last-good memo, and the failure is queued
/// for retry on the next refresh call (the delete→recreate recovery
/// `plugin_refresh.rs`'s tests pin). The watch set itself is STATIC —
/// populated once at boot, never purged by the #1581 `Removed` fold
/// (which owns `known_content`, a different registry) — so gating on
/// membership is stable across removal ticks; see
/// `plugin_watch_set_is_static_across_removed_ticks`.
fn pre_tick_refresh_applies(policy: &GranularityPolicy, changes: &[(PathBuf, ChangeKind)]) -> bool {
    changes
        .iter()
        .any(|(path, _)| policy.is_plugin_watch_target(path))
}

/// Await the configured [`PreTickRefreshHook`] when `changes` touches the
/// plugin watch set; a no-op otherwise (issue #2169).
///
/// Extracted from [`BuildOrchestrator::run_with_boot`]'s drain loop so the
/// hook contract — awaited to completion, full batch handed over, `Err`
/// logged and swallowed — is unit-testable without a live watcher. The
/// loop-level integration test
/// (`pre_tick_hook_gates_the_tick_dispatch_in_the_live_loop`) separately
/// pins that the drain loop actually calls this BEFORE the tick dispatch —
/// a helper nobody awaits at the right seam would read as coverage while
/// guarding nothing (the #1058/#1581 dead-guard lesson).
async fn maybe_pre_tick_refresh(config: &OrchestratorConfig, changes: &[(PathBuf, ChangeKind)]) {
    let Some(hook) = config.pre_tick_refresh.as_ref() else {
        return;
    };
    if !pre_tick_refresh_applies(&config.policy, changes) {
        return;
    }
    let paths: Vec<PathBuf> = changes.iter().map(|(path, _)| path.clone()).collect();
    let refresh_result = hook(paths).await;
    if dev_timing_enabled() {
        eprintln!(
            "[zfb-timing] plugin-refresh: pre-tick refresh completed ok={}",
            refresh_result.is_ok()
        );
    }
    if let Err(err) = refresh_result {
        warn!(
            error = %err,
            "pre-tick plugin refresh failed; ticking on last-good sources"
        );
    }
}

/// Opt-in watch-intake suppression predicate (issue #2345).
///
/// Consulted from [`BuildOrchestrator::run_with_boot`]'s drain loop for
/// every path in every debounced batch, BEFORE any tick processing —
/// before `maybe_pre_tick_refresh`, before the tick dispatch, and
/// therefore before `tick_with_kinds`'s removed-path fold and the
/// discovery hook. A path the predicate returns `true` for is dropped
/// from the batch; a batch left empty skips its tick entirely.
///
/// Owned by the `zfb` command layer, like
/// [`OrchestratorConfig::css_mirror_skip_dir_names`]: this crate stores
/// the closure opaquely and knows nothing about what it matches. The
/// current consumer is the `zfb` command layer, which suppresses
/// in-project temporary files written by the islands bundler. Those files
/// land in a watched directory during each islands pass; without suppression
/// their events would schedule an unnecessary follow-up tick (issue #3215).
///
/// Kind-agnostic on purpose — suppression must cover `Created`,
/// `Modified`, AND `Removed`: a close-after-write can be delivered as
/// `Modified`, `tick_with_kinds`'s existence reconciliation can change a
/// kind after the fact, and a `Removed` path bypasses `plan_for_changes`
/// yet still triggers CSS via the removed-path fold. The invariant is
/// that a suppressed path's event never reaches ANY tick processing.
pub type IntakeSuppressionPredicate = std::sync::Arc<dyn Fn(&Path) -> bool + Send + Sync + 'static>;

/// Apply the configured [`IntakeSuppressionPredicate`] to a debounced
/// batch; identity when no predicate is configured. Split out of
/// [`BuildOrchestrator::run_with_boot`]'s drain loop (mirroring
/// [`pre_tick_refresh_applies`]) so the batch semantics are unit-testable
/// without spinning up a watcher; the loop-level test
/// (`suppressed_only_batches_produce_no_tick_in_the_live_loop`)
/// separately pins that the drain loop actually filters at this seam —
/// a helper nobody calls would read as coverage while guarding nothing
/// (the #1058/#1581 dead-guard lesson).
fn retain_unsuppressed_changes(
    config: &OrchestratorConfig,
    changes: Vec<(PathBuf, ChangeKind)>,
) -> Vec<(PathBuf, ChangeKind)> {
    // Refresh before invoking even the first intake predicate. A rule edit
    // and a previously ignored path may belong to this same batch.
    config
        .policy
        .raw_import_invalidation
        .refresh_linked_package_rules(
            &changes
                .iter()
                .map(|(path, _)| path.clone())
                .collect::<Vec<_>>(),
        );
    let Some(suppress) = config.intake_suppression.as_ref() else {
        return changes;
    };
    let mut exempt_roots: Vec<PathBuf> = config
        .watch_roots
        .iter()
        .map(|root| config.project_root.join(root))
        .collect();
    exempt_roots.extend(config.extra_watch_paths.iter().cloned());
    changes.into_iter().filter(|(path, _)| {
        if suppress(path) { return false; }
        // Intake lacks a reliable file-kind field. A missing/deleted path or
        // directory must pass through, even when a snapshot says ignored.
        if !std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file()) {
            return true;
        }
        let registry = &config.policy.raw_import_invalidation;
        if !registry.linked_package_ignored_and_undeclared(path, false) {
            return true;
        }
        if registry.linked_intake_exempt(path, &exempt_roots) {
            return true;
        }
        if dev_timing_enabled() {
            eprintln!("[zfb-timing] intake: suppressed linked-ignored {} (ignored-and-undeclared file outside watch claims)", path.display());
        }
        false
    }).collect()
}

/// What a [`DiscoveryHook`] invocation did for this tick.
#[derive(Debug, Default)]
pub struct DiscoveryOutcome {
    /// Source pages whose route set changed (newly renderable). Folded
    /// into the tick's plan so they render this tick.
    pub pages: Vec<PageId>,

    /// True when the hook re-bundled and reloaded the renderer in
    /// place. Propagated to [`crate::RebuildPlan::renderer_fresh`] so the
    /// pipeline's per-tick `reload_renderer` call is skipped — one
    /// bundle per tick.
    pub renderer_reloaded: bool,

    /// Absolute dist-root paths that vanished globally from the live
    /// route set during this hook's route-table rebuild (issue #804).
    ///
    /// A Create tick can cause routes to vanish — for example a dynamic
    /// `paths()` that keeps only the N most-recent posts, or an
    /// editor rename delivered as Removed+Created. Because the hook
    /// sets `renderer_reloaded = true`, the pipeline skips its own
    /// `reload_renderer` call and never learns about the vanished paths
    /// through that channel. Carrying them here lets the orchestrator
    /// fold them into [`crate::RebuildPlan::prune_paths`] so the pipeline
    /// still prunes the stale HTML files.
    ///
    /// Values are absolute paths (the hook is responsible for joining
    /// the relative output path with the appropriate dist root).
    pub vanished_output_paths: Vec<PathBuf>,

    /// The hook's refresh, prepared and not yet published (#4992). The
    /// orchestrator forces the tick to apply and hands this to
    /// [`AssetPipeline::apply_prepared`], which adopts it under the
    /// tick/request exclusion after the entry passes; no renderer preparer
    /// runs for the tick. A tick that fails before the adoption drops it,
    /// and the live renderer stays as it was. Mutually exclusive with
    /// [`Self::renderer_reloaded`].
    pub prepared: Option<crate::PreparedRefresh>,

    /// The hook skipped a relevant refresh because the request set
    /// [`DiscoveryChanges::defer_refresh`] (#5002). The orchestrator marks
    /// the tick `ssr_reload_needed`, so the failed tick carries the refresh
    /// until a tick reaches a reload site. Without it, a path only the hook
    /// refreshes (a created directory, or a file under an out-of-root
    /// collection root) would never be published by a tick that recovers
    /// through a client-script-only change.
    pub refresh_deferred: bool,
}

/// Construction-time configuration for [`BuildOrchestrator`].
///
/// `Debug` is hand-written rather than derived because
/// [`external_invalidation`](Self::external_invalidation) holds a boxed
/// closure ([`ExternalInvalidationHook`]) which is not `Debug`.
#[derive(Clone)]
pub struct OrchestratorConfig {
    /// Project root (handed to [`zfb_watcher::Watcher::start`]).
    pub project_root: PathBuf,

    /// Relative source roots to watch. Typical (the zfb command layer's
    /// `DEFAULT_WATCH_ROOTS`, `crates/zfb/src/commands/dev.rs`): `["pages",
    /// "content", "components", "layouts", "styles", "data", "src",
    /// "zfb.config.json", "zfb.config.ts"]` plus any configured collection
    /// path. `public` is deliberately excluded — it is served directly
    /// from disk and does not feed the dep-graph or the renderer (issue
    /// #1165).
    pub watch_roots: Vec<PathBuf>,

    /// Extra absolute paths to watch in addition to `watch_roots`.
    ///
    /// Sourced from `Config::extra_watch_paths` and handed through
    /// verbatim — the caller (the `zfb dev` command layer) is
    /// responsible for canonicalisation + missing-at-boot policy
    /// before populating this. See [`zfb_watcher::Watcher::start_with_extras`].
    ///
    /// Events from these paths fall outside the dependency graph's
    /// coverage and conservatively trigger broader rebuilds — that is
    /// the documented contract for the public `extraWatchPaths`
    /// config field.
    ///
    /// That conservative `PageSelection::All` rebuild remains the
    /// **default**. An informed consumer who knows which external path
    /// backs which page can opt in to narrowing via
    /// [`external_invalidation`](Self::external_invalidation) — the
    /// documented escape hatch (issue #1038).
    pub extra_watch_paths: Vec<PathBuf>,

    /// Granularity policy. Defaults to [`GranularityPolicy::default`].
    pub policy: GranularityPolicy,

    /// Directory-name skip list applied to the CSS sibling-mirror-root
    /// recursive-directory watch (issue #1802, epic #1799) —
    /// [`zfb_watcher::Watcher::sync_recursive_dir_watches`]'s
    /// `skip_dir_names` parameter. Owned by the `zfb` command layer
    /// (`CSS_SIBLING_MIRROR_SKIP_DIRS`); this crate stores it opaquely and
    /// knows nothing about CSS. Empty by default — an empty list means no
    /// suppression, i.e. every file under a registered mirror root is
    /// delivered.
    pub css_mirror_skip_dir_names: Vec<String>,

    /// Optional override for the watcher debounce window. `None` =
    /// `zfb_watcher::DEFAULT_DEBOUNCE` (50ms).
    pub debounce: Option<Duration>,

    /// Which [`WatchBackend`] the dev-loop watcher drives (issue #2174).
    ///
    /// Sourced from `Config::watch_poll_fallback` /
    /// `Config::watch_poll_interval_ms` — the caller (the `zfb dev`
    /// command layer) is responsible for translating those two config
    /// fields into a [`WatchBackend`] value before populating this.
    /// Default: [`WatchBackend::Native`], matching pre-#2174 behavior.
    pub backend: WatchBackend,

    /// Opt-in external-change narrowing hook (issue #1038).
    ///
    /// `None` (the default) keeps the conservative contract: every
    /// `extraWatchPaths` change triggers a full `PageSelection::All`
    /// rebuild. `Some(hook)` lets an informed consumer narrow an external
    /// change to the specific pages it backs — see
    /// [`ExternalInvalidationHook`] for the `Some`/`None` semantics. The
    /// hook only ever narrows the page set; the SSR host reload still
    /// fires for every external change.
    pub external_invalidation: Option<ExternalInvalidationHook>,

    /// Optional async pre-tick plugin-refresh hook (issue #2169).
    ///
    /// `None` (the default) keeps the pre-#2169 behavior: a plugin
    /// virtual-module watch-file change ticks on whatever source text the
    /// shared store already holds. `Some(hook)` makes the drain loop
    /// await the hook to completion before dispatching any tick whose
    /// batch touches the plugin watch set — see [`PreTickRefreshHook`]
    /// for the full contract (state-mutating, never narrows the plan,
    /// errors are logged and the tick proceeds).
    pub pre_tick_refresh: Option<PreTickRefreshHook>,

    /// Opt-in watch-intake suppression predicate (issue #2345).
    ///
    /// `None` (the default) delivers every debounced batch to the tick
    /// unchanged. `Some(predicate)` drops matching paths from every
    /// batch before ANY tick processing, regardless of change kind —
    /// see [`IntakeSuppressionPredicate`] for the full contract and why
    /// it must stay kind-agnostic. Owned by the `zfb` command layer;
    /// stored opaquely here.
    pub intake_suppression: Option<IntakeSuppressionPredicate>,

    /// Edit-tick renderer preparation hook (issue #4991). `None` (the
    /// default) leaves the whole refresh to the pipeline's
    /// [`crate::RendererReloader`], which runs under the pipeline's
    /// tick/request exclusion.
    ///
    /// When set, a tick whose plan makes the pipeline reload the renderer
    /// calls it after planning and before
    /// [`AssetPipeline::apply_prepared`], so the bundle is built without the
    /// exclusion and the pipeline only adopts it. It is not called for a
    /// tick the discovery hook already refreshed (`renderer_fresh`) or for a
    /// tick with no renderer work.
    pub renderer_preparer: Option<crate::RendererPreparer>,

    /// Per-tick report hook. `None` (the default) reports nothing.
    pub tick_report: Option<TickReportHook>,

    /// Called with the error of every failed watcher tick (cli-4: `zfb dev`
    /// shows it in the browser). `None` (the default) only prints it.
    pub tick_failure: Option<TickFailureHook>,
}

impl std::fmt::Debug for OrchestratorConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OrchestratorConfig")
            .field("project_root", &self.project_root)
            .field("watch_roots", &self.watch_roots)
            .field("extra_watch_paths", &self.extra_watch_paths)
            .field("policy", &self.policy)
            .field("css_mirror_skip_dir_names", &self.css_mirror_skip_dir_names)
            .field("debounce", &self.debounce)
            .field("backend", &self.backend)
            .field(
                "external_invalidation",
                &self.external_invalidation.as_ref().map(|_| "<hook>"),
            )
            .field(
                "pre_tick_refresh",
                &self.pre_tick_refresh.as_ref().map(|_| "<hook>"),
            )
            .field(
                "intake_suppression",
                &self.intake_suppression.as_ref().map(|_| "<predicate>"),
            )
            .field(
                "renderer_preparer",
                &self.renderer_preparer.as_ref().map(|_| "<hook>"),
            )
            .field("tick_report", &self.tick_report.as_ref().map(|_| "<hook>"))
            .field(
                "tick_failure",
                &self.tick_failure.as_ref().map(|_| "<hook>"),
            )
            .finish()
    }
}

impl OrchestratorConfig {
    /// Convenience: build a config from `(project_root, watch_roots)`
    /// with the default policy and debounce, no extra watch paths, and
    /// no external-invalidation hook.
    pub fn new(project_root: impl Into<PathBuf>, watch_roots: Vec<PathBuf>) -> Self {
        Self {
            project_root: project_root.into(),
            watch_roots,
            extra_watch_paths: Vec::new(),
            policy: GranularityPolicy::default(),
            css_mirror_skip_dir_names: Vec::new(),
            debounce: None,
            backend: WatchBackend::default(),
            external_invalidation: None,
            pre_tick_refresh: None,
            intake_suppression: None,
            renderer_preparer: None,
            tick_report: None,
            tick_failure: None,
        }
    }

    /// Set the per-tick report hook (chainable). See [`TickReportHook`].
    pub fn with_tick_report(mut self, hook: TickReportHook) -> Self {
        self.tick_report = Some(hook);
        self
    }

    /// Set the failed-tick hook (chainable). See [`TickFailureHook`].
    pub fn with_tick_failure(mut self, hook: TickFailureHook) -> Self {
        self.tick_failure = Some(hook);
        self
    }

    /// Set the edit-tick renderer preparation hook (chainable, issue #4991).
    /// See [`Self::renderer_preparer`].
    pub fn with_renderer_preparer(mut self, preparer: crate::RendererPreparer) -> Self {
        self.renderer_preparer = Some(preparer);
        self
    }

    /// Override the policy (chainable).
    pub fn with_policy(mut self, policy: GranularityPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Set the CSS sibling-mirror-root skip-dir names (chainable, issue
    /// #1802). See [`Self::css_mirror_skip_dir_names`].
    pub fn with_css_mirror_skip_dir_names(mut self, names: Vec<String>) -> Self {
        self.css_mirror_skip_dir_names = names;
        self
    }

    /// Override the debounce window (chainable).
    pub fn with_debounce(mut self, debounce: Duration) -> Self {
        self.debounce = Some(debounce);
        self
    }

    /// Override the watch backend (chainable, issue #2174). See
    /// [`Self::backend`].
    pub fn with_backend(mut self, backend: WatchBackend) -> Self {
        self.backend = backend;
        self
    }

    /// Set the extra (absolute) watch paths (chainable). Each entry is
    /// expected to be absolute and already canonicalised by the caller.
    pub fn with_extra_watch_paths(mut self, paths: Vec<PathBuf>) -> Self {
        self.extra_watch_paths = paths;
        self
    }

    /// Set the opt-in external-change narrowing hook (chainable, issue
    /// #1038). See [`ExternalInvalidationHook`]. Without this, external
    /// changes keep the conservative `PageSelection::All` default.
    pub fn with_external_invalidation(mut self, hook: ExternalInvalidationHook) -> Self {
        self.external_invalidation = Some(hook);
        self
    }

    /// Set the async pre-tick plugin-refresh hook (chainable, issue
    /// #2169). See [`PreTickRefreshHook`]. Without this, plugin
    /// virtual-module watch-file changes tick on the store's existing
    /// (possibly stale) source text.
    pub fn with_pre_tick_refresh(mut self, hook: PreTickRefreshHook) -> Self {
        self.pre_tick_refresh = Some(hook);
        self
    }

    /// Set the watch-intake suppression predicate (chainable, issue
    /// #2345). See [`IntakeSuppressionPredicate`]. Without this, every
    /// debounced batch reaches the tick unchanged.
    pub fn with_intake_suppression(mut self, predicate: IntakeSuppressionPredicate) -> Self {
        self.intake_suppression = Some(predicate);
        self
    }
}

/// Whether a changed source is an entry to the browser-islands scan.
///
/// The scanner starts from script pages as well as imports under configured
/// islands roots. Page edits can therefore add or remove boundary children even
/// when none of their imported component files changed. Conventional client
/// script sidecars under `pages/` are not scanner entries.
fn is_islands_scan_input(policy: &GranularityPolicy, class: PathClass, path: &Path) -> bool {
    match class {
        PathClass::Page => {
            !zfb_types::is_page_sidecar_file(path)
                && !zfb_types::is_client_script_file(path)
                && path
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| zfb_types::SCRIPT_PAGE_EXTENSIONS.contains(&extension))
        }
        PathClass::Module => policy.is_islands_candidate(path),
        _ => false,
    }
}

/// Pure derivation of the [`WatchOptions`] used to start the dev-loop
/// watcher (issue #2174): the configured debounce (or
/// [`zfb_watcher::DEFAULT_DEBOUNCE`] when absent) plus the configured
/// backend. Split out of [`BuildOrchestrator::run_with_boot`] so backend
/// selection is unit-testable without booting a real watcher.
fn watch_options_for(config: &OrchestratorConfig) -> WatchOptions {
    let debounce = config.debounce.unwrap_or(zfb_watcher::DEFAULT_DEBOUNCE);
    WatchOptions::default()
        .with_debounce(debounce)
        .with_backend(config.backend)
        .with_exact_files(
            [
                "zfb.config.json",
                "zfb.config.ts",
                crate::bundler::MDX_COMPONENTS_FILENAME,
            ]
            .map(|name| config.project_root.join(name)),
        )
}

static TICK_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A number that changes whenever any orchestrator in this process starts a
/// tick. A result computed for one tick (the shared islands scan, #5269) is
/// reused only while this number is unchanged, so it never reaches a later
/// tick. Several orchestrators in one process only cause extra misses.
pub fn tick_epoch() -> u64 {
    TICK_EPOCH.load(std::sync::atomic::Ordering::SeqCst)
}

/// Start a new [`tick_epoch`]. Every tick does this first; a test may call
/// it to stand for a tick.
pub fn begin_tick_epoch() {
    TICK_EPOCH.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

/// The dev-loop orchestrator.
///
/// `P` is the [`AssetPipeline`] implementation (typically
/// [`crate::DevAssetPipeline`]).
pub struct BuildOrchestrator<P: AssetPipeline> {
    config: OrchestratorConfig,
    graph: Arc<Mutex<DependencyGraph>>,
    pipeline: P,
}

impl<P: AssetPipeline> BuildOrchestrator<P> {
    /// Construct a new orchestrator. The graph is shared via
    /// `Arc<Mutex<…>>` so the resolver/loader can mutate it (via
    /// `DependencyGraph::upsert`) while the orchestrator reads from it.
    pub fn new(
        config: OrchestratorConfig,
        graph: Arc<Mutex<DependencyGraph>>,
        pipeline: P,
    ) -> Self {
        Self {
            config,
            graph,
            pipeline,
        }
    }

    /// Borrow the underlying graph (for the resolver to mutate before /
    /// during the run).
    pub fn graph(&self) -> &Arc<Mutex<DependencyGraph>> {
        &self.graph
    }

    /// Borrow the policy.
    pub fn policy(&self) -> &GranularityPolicy {
        &self.config.policy
    }

    /// Class-agnostic containment test: does `path` live inside a
    /// registered CSS sibling-mirror root (issue #1802's `css_mirror_roots`
    /// registry), once the two containment rules below are applied? It
    /// answers the mirror-root policy question independently of `PathClass`;
    /// `discover_css_source_files` applies the source-extension allowlist.
    /// Split out of `content_under_css_mirror_root` in #2077 so the
    /// REMOVED-path fold (`tick_with_kinds`) can consult it for every path
    /// class, not just the three the live-edit arms happen to gate on.
    ///
    /// Two containment rules ride on top of the bare subtree test:
    ///
    /// - **Non-degeneracy.** A root that CONTAINS `project_root` would match
    ///   every path in the project and silently convert this into the
    ///   rejected option (a). `SiblingMirrorPlan`'s `resolve_mirror_root`
    ///   never publishes such a root (pinned by
    ///   `bundler::tests::resolve_mirror_root_never_returns_an_ancestor_of_project_root`),
    ///   so this is defense in depth against a future claim-policy change —
    ///   not a live condition.
    /// - **Infra skip-dirs.** Wind source discovery and this gate share the
    ///   `CSS_SIBLING_MIRROR_SKIP_DIRS` list (`dist/`, `node_modules/`, …)
    ///   at any depth under a mirror root. The list is threaded down through
    ///   [`OrchestratorConfig::css_mirror_skip_dir_names`] — the SAME value
    ///   the recursive-directory watch already suppresses on — rather than
    ///   re-spelled here, so the two can never drift into different
    ///   definitions of a claimed mirror region.
    fn path_under_css_mirror_root(&self, path: &Path) -> bool {
        self.inside_watched_css_root(self.config.policy.css_mirror_root_match(path), &[])
            || self.inside_watched_css_root(
                self.config.policy.css_package_root_match(path),
                PACKAGE_ROOT_TRAVERSED_DIR_NAMES,
            )
    }

    /// The two containment rules above for one matched root; `traversed`
    /// names are skip dirs this root still walks.
    fn inside_watched_css_root(
        &self,
        matched: Option<(PathBuf, PathBuf)>,
        traversed: &[&str],
    ) -> bool {
        let Some((root, relative)) = matched else {
            return false;
        };
        let root_swallows_the_project =
            crate::policy::RawImportInvalidation::path_aliases(&self.config.project_root)
                .iter()
                .any(|project_alias| project_alias.starts_with(&root));
        if root_swallows_the_project {
            return false;
        }
        !relative.components().any(|component| match component {
            std::path::Component::Normal(name) => {
                self.config
                    .css_mirror_skip_dir_names
                    .iter()
                    .any(|skip| name == std::ffi::OsStr::new(skip))
                    && !traversed
                        .iter()
                        .any(|kept| name == std::ffi::OsStr::new(kept))
            }
            _ => false,
        })
    }

    /// Issue #1819 (epic #1995) — option (b): a `PathClass::Content` change
    /// (`.md`/`.mdx`) must rerun the wind candidate discovery ONLY when it lies
    /// under a registered CSS sibling-mirror root. Thin class-gated wrapper
    /// around [`Self::path_under_css_mirror_root`] for the LIVE-edit arms
    /// (`plan_for_changes`'s three call sites) — behaviourally identical to
    /// the pre-#2077 combined function for every class it ever accepted.
    ///
    /// `discover_css_source_files` (`crates/zfb/src/commands/build.rs`) includes
    /// `.md`/`.mdx` inside a claimed mirror root, so a utility class authored
    /// only in a sibling markdown file is part of the wind input. But #1288's
    /// `mark_css` rule is gated on `PathClass::Module` alone and never fired
    /// for it. The symptom is dev-loop only: prod builds rescan unconditionally.
    ///
    /// Deliberately NOT unconditional on `Content`: that would make every
    /// ordinary markdown edit rerun the wind candidate discovery, which is a real
    /// dev-loop cost on content-heavy sites. The mirror-root gate is what
    /// keeps in-root content edits as cheap as they are today.
    ///
    /// `Data` and `External` ride along with `Content` through the same
    /// mirror-root gate. The classifier recognizes more extensions than the
    /// wind source allowlist; `discover_css_source_files` remains the authority
    /// on which files contribute candidates. These classes keep the
    /// invalidation decision independent of the caller's file-class branch —
    /// an out-of-root path never classifies `Page`, while `Module` and `Style`
    /// already `mark_css` unconditionally.
    ///
    /// This is a CSS-rerun signal and nothing else — it never touches page
    /// selection (see the `PageSelection::All` note in the
    /// `Page | Module | Content | Data` arm).
    fn content_under_css_mirror_root(&self, class: PathClass, path: &Path) -> bool {
        if !matches!(
            class,
            PathClass::Content | PathClass::Data | PathClass::External
        ) {
            return false;
        }
        self.path_under_css_mirror_root(path)
    }

    /// Apply the plugin virtual-module invalidation for `path` when it is a
    /// registered `watchFiles` entry (issues #2169 / #2181); a no-op
    /// otherwise.
    ///
    /// A plugin watch file is a dependency of whatever imports the owning
    /// loader's virtual module: the SSR bundle, islands, client scripts,
    /// the CSS content scan, and any PRERENDERED page whose committed HTML
    /// embeds the virtual module's value. The pre-tick refresh
    /// ([`PreTickRefreshHook`]) updates the STORE; these flags are what
    /// rebuild the consumers that read it — without them an
    /// `External`-classified watch file never reruns islands/
    /// client-scripts/CSS, and an `Asset`-classified one produces a no-op
    /// plan, leaving the freshly refreshed source unshipped (codex review,
    /// #2169).
    ///
    /// Everything here is deliberately blunt, including the
    /// `PageSelection::All`. WHICH pages or bundles import a given virtual
    /// specifier is not knowable at this layer: the loader reads its watch
    /// files through `node:fs`, a read no dependency edge can record. A
    /// watch file inside the project root under an unrecognized directory
    /// (e.g. `plugin-watched/note.txt`) therefore classifies as
    /// `PathClass::Unclassified`, whose arm consults only
    /// `graph.dirty_pages` — empty — so a prerendered consumer page kept
    /// re-serving stale committed HTML indefinitely (#2181). `All` is the
    /// same first cut the `External` arm already takes; narrowing it would
    /// need per-specifier consumer provenance nothing here has (#1583).
    ///
    /// Called from THREE sites, all of which a watch target can reach:
    ///
    /// 1. the classified-path fold in [`Self::plan_for_changes`] — the
    ///    ordinary live-edit path;
    /// 2. that fold's `external_invalidation` override branch (#1038),
    ///    which `continue`s before reaching site 1. That hook narrows page
    ///    SELECTION only and never the asset-rebuild flags — the rule the
    ///    branch's other `mark_*` re-applications already encode — and for
    ///    a watch target it cannot inform page selection either, since the
    ///    virtual-module edge it would need does not exist in the graph;
    /// 3. [`Self::tick_with_kinds`]'s removed-path fold, which the
    ///    `plan_paths` filter likewise keeps away from site 1.
    fn apply_plugin_watch_invalidation(&self, plan: &mut RebuildPlan, path: &Path) {
        if !self.config.policy.is_plugin_watch_target(path) {
            return;
        }
        plan.mark_pages(PageSelection::All);
        plan.mark_islands();
        plan.mark_client_scripts();
        plan.mark_css();
        plan.mark_ssr_reload_needed();
    }

    /// Build a plan from a list of changed paths. Pure: does not call
    /// the pipeline.
    ///
    /// This is the heart of the orchestrator — split out so tests can
    /// exercise the policy + graph fold without spinning up a watcher.
    pub fn plan_for_changes<I, P2>(&self, changes: I) -> RebuildPlan
    where
        I: IntoIterator<Item = P2>,
        P2: Into<PathBuf>,
    {
        self.plan_for_changes_with(changes, FoldOptions::default())
    }

    /// [`Self::plan_for_changes`] with explicit [`FoldOptions`].
    fn plan_for_changes_with<I, P2>(&self, changes: I, options: FoldOptions<'_>) -> RebuildPlan
    where
        I: IntoIterator<Item = P2>,
        P2: Into<PathBuf>,
    {
        let mut plan = RebuildPlan::empty();

        // Materialise the change set so we can run the external-invalidation
        // hook in a pre-pass (no lock held) before the graph-locked fold.
        let paths: Vec<PathBuf> = changes.into_iter().map(Into::into).collect();

        // Opt-in external-change narrowing pre-pass (issue #1038).
        //
        // Consult the consumer's `external_invalidation` hook for every
        // OUT-OF-ROOT change — i.e. a path that does not live under
        // `project_root`, which is exactly the `extraWatchPaths` channel.
        // Keying on out-of-root rather than on `PathClass::External`
        // matters: a watched external file with a whitelisted extension
        // (e.g. a skill `foo.mdx`) classifies as `Content`/`Module`/…,
        // never reaching the `External` arm — yet it is the issue's
        // primary `foo.mdx → /skills/foo` use case. Intercepting here
        // makes those narrowable too.
        //
        // CRITICAL: the hook is invoked here, BEFORE the graph mutex is
        // locked below. A consumer hook commonly captures the same
        // `Arc<Mutex<DependencyGraph>>` handed to `BuildOrchestrator::new`
        // (to derive or validate page ids); calling it under the graph
        // lock would deadlock the dev loop. Mirrors why `DiscoveryHook`
        // runs outside `plan_for_changes`.
        //
        // Only `Some(pages)` verdicts are recorded. `None` (or no hook)
        // leaves the path absent from the map so the locked fold below
        // applies the unchanged conservative default (`External` → `All`,
        // or the whitelisted-extension class arm's own `All` fallback).
        let external_overrides: std::collections::HashMap<&PathBuf, PageSelection> = match self
            .config
            .external_invalidation
            .as_ref()
            .filter(|_| !options.skip_external_hook)
        {
            Some(hook) => paths
                .iter()
                .filter(|p| p.strip_prefix(&self.config.project_root).is_err())
                .filter_map(|p| {
                    hook(p).map(|pages| (p, PageSelection::Specific(pages.into_iter().collect())))
                })
                .collect(),
            None => std::collections::HashMap::new(),
        };

        // Recover from poisoning rather than crashing the long-running
        // dev loop: a panicked previous holder leaves the mutex
        // poisoned, but the graph data itself is still consistent for
        // our purposes. Surface the recovery via warn so the operator
        // notices the upstream panic instead of silently absorbing it.
        let graph = self.graph.lock().unwrap_or_else(|p| {
            warn!(
                site = "plan_for_changes",
                "graph mutex poisoned, recovering"
            );
            p.into_inner()
        });

        let mut changes_iter = paths.iter();
        while let Some(path) = changes_iter.next() {
            let path: PathBuf = path.clone();
            plan.record_trigger(path.clone());
            // Files have already passed the watcher admission rules. Do not
            // predict esbuild's loader/resolution graph from the path class:
            // JSON, CSS, and arbitrary file-loader inputs can change identity.
            if self.config.policy.refresh_browser_graph
                && !(options.modified.contains(&path)
                    && self.config.policy.bundles_ignore_stylesheet_bytes(&path))
            {
                plan.mark_islands();
                plan.mark_ssr_reload_needed();
            }
            // CSS source membership belongs to the consumer. Keep every
            // path, including those claimed by the external override below.
            plan.css_changes.record_upsert(path.clone());
            // A declared package manifest is CSS input even when its .json
            // path lies under node_modules and classifies as Data. Root
            // config edits also invalidate CSS without relying on graph globals.
            if self.config.policy.is_css_manifest(&path)
                || is_css_config_path(&self.config.project_root, &path)
            {
                plan.mark_css();
            }

            // External-narrowing override (issue #1038): a configured hook
            // mapped this out-of-root path to a specific page set in the
            // pre-pass above. Apply that page-set verdict and skip the
            // graph-classified arms' OWN page selection — the verdict
            // supersedes the conservative default for this path. The SSR
            // host reload still fires (the hook narrows the page set, never
            // the reload), matching the unchanged `External` contract.
            //
            // The asset-rebuild flags, however, are NOT the hook's to
            // narrow: a hook narrowing an external CSS file or an islands
            // module still needs the corresponding asset rebuild, or the
            // consumer is left with a stale CSS / islands bundle. So we
            // classify the path and additively re-apply the SAME
            // asset-flag side effects (`rerun_css` / `rerun_islands` /
            // client-scripts) the matching class arm would have set — but
            // none of its page-selection side effects.
            if let Some(selection) = external_overrides.get(&path) {
                plan.mark_pages(selection.clone());
                plan.mark_ssr_reload_needed();

                let class = classify_change_with_content_roots(
                    &path,
                    &self.config.project_root,
                    &self.config.policy.content_roots,
                    |p| graph.is_global(p),
                );
                if class == PathClass::Style {
                    plan.mark_css();
                }
                // #1288/#1804 — the same unconditional Module→mark_css rule
                // the main classified-path arm below applies (a `.tsx` edit
                // may author a new utility class) must also apply
                // here: a narrowing hook only overrides the page SELECTION,
                // not the asset-rebuild flags (see the comment above this
                // arm), and without this line a hook-narrowed external
                // Module edit silently dropped the CSS content rescan.
                if matches!(class, PathClass::Module) {
                    plan.mark_css();
                }
                // #1819 — same reasoning one step further: a hook-narrowed
                // external path that happens to live under a claimed CSS
                // mirror root is still CSS input, and the hook narrows the
                // page SELECTION only.
                if self.content_under_css_mirror_root(class, &path) {
                    plan.mark_css();
                }
                if is_islands_scan_input(&self.config.policy, class, &path) {
                    plan.mark_islands();
                }
                if self.config.policy.is_islands_dependency(&path) {
                    plan.mark_islands();
                }
                if self.config.policy.is_client_script_candidate(&path)
                    || self.config.policy.is_client_script_raw_target(&path)
                    || self.config.policy.is_client_script_worker_target(&path)
                    || self.config.policy.is_client_script_sibling_target(&path)
                {
                    plan.mark_client_scripts();
                }
                // #2181 — same reasoning as the asset flags above, one step
                // further: this branch `continue`s past the classified-path
                // fold, so an out-of-root plugin watch file that the hook
                // returned a verdict for would otherwise skip its
                // invalidation entirely and leave prerendered virtual-module
                // consumers stale. The hook cannot narrow this: the edge it
                // would need does not exist in the graph. See
                // [`Self::apply_plugin_watch_invalidation`].
                self.apply_plugin_watch_invalidation(&mut plan, &path);
                continue;
            }

            let class = classify_change_with_content_roots(
                &path,
                &self.config.project_root,
                &self.config.policy.content_roots,
                |p| graph.is_global(p),
            );

            match class {
                PathClass::Global => {
                    // Nuke and pave: every page, every sub-pipeline.
                    // Drain the rest of the iterator into `triggers`
                    // first so we don't lose the paths from later
                    // changes in the same tick — the caller still
                    // wants to know about them for logging.
                    //
                    // `path` is already in `plan.triggers` (recorded by
                    // `plan.record_trigger(path.clone())` above), so the
                    // `mem::take` covers it. Pushing `path` again here
                    // would duplicate it — leave it to the take.
                    let mut full = RebuildPlan::full_rebuild();
                    full.triggers = std::mem::take(&mut plan.triggers);
                    full.css_changes = std::mem::take(&mut plan.css_changes);
                    let _ = path;
                    for remaining in changes_iter {
                        full.triggers.push(remaining.clone());
                        full.css_changes.record_upsert(remaining.clone());
                    }
                    return full;
                }
                PathClass::Page | PathClass::Module | PathClass::Content | PathClass::Data => {
                    let dirty: PageSelection = graph.dirty_pages(&path).into();
                    // Precise per-route selection backed by the dev `Module`
                    // edges populated from esbuild's metafile (#1284/#1287).
                    // Fall back to `PageSelection::All` ONLY when the path is
                    // genuinely UNKNOWN to the graph (no page / dep / global
                    // record) — then a whole-site rebuild is the conservative
                    // choice (cold start, or a file the graph never resolved).
                    // When the graph DOES know the path but maps it to an empty
                    // consumer set, that empty result is authoritative — the
                    // blunt All-fallback on every component edit was exactly the
                    // imprecise whole-site re-render the metafile edges remove.
                    // `PageSelection::All` is still expanded by `resolve_all` to
                    // the known page list before the pipeline runs.
                    let known = graph.knows(&path);
                    // #5002 — a created page source whose discovery refresh
                    // was deferred has no `Module` edges yet, but it is not
                    // an unknown dependency: the refresh that publishes it
                    // reports it as a changed route source, which the
                    // pipeline folds into that tick's selection
                    // (`fold_changed_sources`). `ssr_reload_needed` below
                    // carries the refresh there. Content keeps the
                    // fallback: it is what selects aggregate listings, as on
                    // a non-deferred creation.
                    let deferred_page =
                        class == PathClass::Page && options.deferred_creations.contains(&path);
                    let effective = if dirty.is_empty() && !known && !deferred_page {
                        PageSelection::All
                    } else {
                        dirty
                    };
                    plan.mark_pages(effective);
                    // Content/Page/Module/Data changes may affect SSR output —
                    // flag the plan so the pipeline reloads the V8 host even
                    // on SSR-only projects where pages is always empty (issue #807).
                    plan.mark_ssr_reload_needed();

                    // Script pages are scanner roots: editing a boundary in
                    // the route changes the validated registry even when its
                    // component imports are unchanged. Client-script sidecars
                    // are excluded by `is_islands_scan_input`.
                    if is_islands_scan_input(&self.config.policy, class, &path) {
                        plan.mark_islands();
                    }
                    // #1288 — a component (`.tsx` `Module`) edit may author a
                    // new utility class (symptom C). The CSS content
                    // scan only re-runs on `rerun_css`, which a `.css` edit
                    // sets today; a `.tsx` edit did not. Re-run the content
                    // scan so a newly-introduced class is emitted into
                    // `/assets/styles.css` without touching the CSS entry.
                    if matches!(class, PathClass::Module) {
                        plan.mark_css();
                    }
                    // #1819 (epic #1995) — the mirror-root half of the same
                    // rule for `.md`/`.mdx`. See
                    // `content_under_css_mirror_root`.
                    if self.content_under_css_mirror_root(class, &path) {
                        plan.mark_css();
                    }
                }
                PathClass::Style => {
                    plan.mark_css();
                    // CSS sources may also be referenced as deps of pages
                    // (CSS Modules imported from a .tsx). Honour the
                    // graph for those.
                    let dirty: PageSelection = graph.dirty_pages(&path).into();
                    plan.mark_pages(dirty);
                }
                PathClass::Asset => {
                    // No page re-render. The orchestrator does not yet
                    // copy `public/**` into dist/ — that's the
                    // responsibility of the bin crate's setup step.
                    debug!(path = %path.display(), "asset change, no rebuild needed");
                }
                PathClass::Unclassified => {
                    // Defensive: maybe the graph knows about this path
                    // via an explicit dep. If so, dirty those pages; if
                    // not, do nothing.
                    let dirty: PageSelection = graph.dirty_pages(&path).into();
                    plan.mark_pages(dirty);
                }
                PathClass::External => {
                    // An out-of-root file change from the
                    // `extraWatchPaths` channel (issue #368). The user
                    // opted in to watching that path; the graph has no
                    // edges for it so consulting `dirty_pages` is a
                    // no-op. Trigger a conservative `PageSelection::All`
                    // rebuild so edits to e.g. `logo.png` or
                    // `schema.graphql` under an extra watch root
                    // actually re-render. Deep-review fix (PR #376).
                    //
                    // Opt-in narrowing (issue #1038) is applied EARLIER —
                    // see the `external_overrides` interception at the top
                    // of the loop, which catches every out-of-root path
                    // (not only the non-whitelisted-extension ones that
                    // reach this arm), so a whitelisted external file like
                    // `skills/foo.mdx` is also narrowable.
                    plan.mark_pages(PageSelection::All);
                    plan.mark_ssr_reload_needed();
                    // #1819 (epic #1995) — a whole-site page re-render does
                    // NOT rerun the CSS content scan. An external file under
                    // a claimed CSS mirror root is wind candidate input,
                    // so it needs the flag explicitly.
                    if self.content_under_css_mirror_root(class, &path) {
                        plan.mark_css();
                    }
                }
            }

            // Client-script rebuild trigger — evaluated after the class
            // switch so it fires for ALL three discovery roots:
            //
            // - `components/` and `src/` files classify as `Module`, which
            //   the class match above already handles for islands. Client
            //   scripts under these roots also need the client-scripts pass.
            // - `pages/` files classify as `Page`, NOT `Module`, so the
            //   `is_islands_candidate` gate in the Module branch never fires
            //   for them. We check `is_client_script_candidate` here, outside
            //   the match, so `pages/analytics.client.ts` triggers a rebuild
            //   even though it's classified as a Page change.
            //
            // `Global` already returns early with `full_rebuild()` which sets
            // `rerun_client_scripts = true`, so we never reach this point on a
            // Global change — the `is_client_script_candidate` guard here is
            // therefore only ever evaluated for non-Global changes.
            if self.config.policy.is_islands_dependency(&path) {
                plan.mark_islands();
            }
            if self.config.policy.is_client_script_candidate(&path)
                || self.config.policy.is_client_script_raw_target(&path)
                || self.config.policy.is_client_script_worker_target(&path)
                || self.config.policy.is_client_script_sibling_target(&path)
            {
                plan.mark_client_scripts();
            }
            // Issues #2169 / #2181 — a plugin virtual-module watch file (a
            // loader's `watchFiles` entry) invalidates every consumer that
            // could read the refreshed source, plus every page, regardless
            // of how the path itself classifies. See
            // [`Self::apply_plugin_watch_invalidation`].
            self.apply_plugin_watch_invalidation(&mut plan, &path);
            // Issue #3162 — a file the live SSR bundle imports must re-bundle
            // the SSR host whatever it classifies as: an in-root
            // `packages/...` dependency can land in `Unclassified` or
            // `Asset`, whose arms never reload. The graph's `Module` edges
            // for it are merged in additively; every other arm already
            // selected at least these pages.
            if self.config.policy.is_ssr_module_dependency(&path) {
                plan.mark_ssr_reload_needed();
                let ssr_dirty: PageSelection = graph.dirty_pages(&path).into();
                plan.mark_pages(ssr_dirty);
            }
        }

        plan
    }

    /// Resolve [`PageSelection::All`] to an explicit page list using the
    /// graph's known pages. Required before handing the plan to a
    /// pipeline.
    fn resolve_all(&self, plan: &mut RebuildPlan) {
        if plan.pages.is_all() {
            let graph = self.graph.lock().unwrap_or_else(|p| {
                warn!(site = "resolve_all", "graph mutex poisoned, recovering");
                p.into_inner()
            });
            let pages: std::collections::BTreeSet<_> = graph.pages().into_iter().collect();
            plan.pages = PageSelection::Specific(pages);
        }
    }

    /// One-shot tick: take an iterator of changes, build a plan,
    /// resolve "All" against the graph, hand to the pipeline, return
    /// the outcome.
    ///
    /// Returns `Ok(None)` if the plan was a no-op.
    pub fn tick<I, P2>(&self, changes: I, ctx: &BuildContext) -> Result<Option<BuildOutcome>>
    where
        I: IntoIterator<Item = P2>,
        P2: Into<PathBuf>,
    {
        begin_tick_epoch();
        let mut plan = self.plan_for_changes(changes);
        // #5002 — decided from the tick's own plan, before the carry joins it.
        let carry = self.pipeline.take_failed_tick_carry();
        let prepare_outside_lock = reruns_every_pending_runner(&carry, &plan);
        if self.merge_failed_tick_carry(carry, &mut plan) {
            if let Some(narrowing) = plan.content_narrowing.as_mut() {
                narrowing.fan_out_safe = false;
            }
        }
        if plan.is_noop() {
            return Ok(None);
        }
        self.resolve_all(&mut plan);
        // After resolution an `All` plan can become an empty plan (the
        // graph has zero pages). Treat that as a no-op rather than
        // erroring out of the pipeline UNLESS an SSR-only reload is needed
        // (SSR-only projects have zero SSG pages but still require a
        // renderer refresh on every relevant tick — issue #807).
        if plan.pages.is_empty()
            && !plan.rerun_css
            && !plan.rerun_islands
            && !plan.rerun_client_scripts
            && !plan.ssr_reload_needed
        {
            return Ok(None);
        }
        let outcome = self.apply_plan(&plan, ctx, None, prepare_outside_lock)?;
        Ok(Some(outcome))
    }

    /// Fold the work failed ticks left undone, taken from the pipeline with
    /// [`AssetPipeline::take_failed_tick_carry`], into `plan` (issue #4993).
    /// Runs before the no-op check, so a tick that would do nothing on its
    /// own still services the carry, and before the preparer runs, so a
    /// carried selection bundles outside the pipeline's exclusion. Returns
    /// whether the carry widened the tick's page or renderer work, which
    /// content-edit narrowing cannot account for.
    fn merge_failed_tick_carry(
        &self,
        carry: crate::FailedTickCarry,
        plan: &mut RebuildPlan,
    ) -> bool {
        if carry.is_empty() {
            return false;
        }
        if dev_timing_enabled() {
            eprintln!(
                "[zfb-timing] failed-tick carry: pages={} islands={} client_scripts={} ssr_reload={}",
                carry.pages.len(),
                carry.rerun_islands,
                carry.rerun_client_scripts,
                carry.ssr_reload_needed
            );
        }
        carry.apply_to(plan)
    }

    /// Whether this tick may prepare a renderer refresh outside the
    /// pipeline's exclusion while `carry` is pending (issue #5002). With an
    /// island or client-script pass carried, only a tick whose own changes
    /// re-run every carried runner may: any other tick fails at that pass,
    /// before the adoption, and would discard the bundle and candidate host.
    ///
    /// The decision needs the tick's own runner flags before the discovery
    /// hook runs, but the plan fold itself must stay after the hook: the
    /// hook's preparation upserts the new routes' `Module` edges into the
    /// graph (`populate_module_edges`), and a created page folded before
    /// that is unknown and selects every page. So the flags come from a
    /// separate fold of the same changes, plus the removal side effects.
    /// Only a carry with a pending runner pays for it.
    ///
    /// That fold skips the consumer's `external_invalidation` hook, so the
    /// hook runs once per tick. A hook verdict narrows page selection and
    /// re-applies the class arm's runner flags, so skipping it changes the
    /// flags only for an out-of-root global path, which then folds as a full
    /// rebuild: more runners, never fewer. The worst case is a preparation
    /// the tick discards, as before #5002.
    fn may_prepare_outside_lock(
        &self,
        carry: &crate::FailedTickCarry,
        plan_paths: &[PathBuf],
        modified: &[PathBuf],
        removed: &[PathBuf],
    ) -> bool {
        if !carry.rerun_islands && !carry.rerun_client_scripts {
            return true;
        }
        let mut own = self.plan_for_changes_with(
            plan_paths.iter().cloned(),
            FoldOptions {
                skip_external_hook: true,
                modified,
                ..FoldOptions::default()
            },
        );
        self.fold_removed_paths(&mut own, removed);
        let allowed = reruns_every_pending_runner(carry, &own);
        if dev_timing_enabled() {
            eprintln!(
                "[zfb-timing] carry-prepare: outside_lock={allowed} carried_islands={} carried_client_scripts={} own_islands={} own_client_scripts={}",
                carry.rerun_islands,
                carry.rerun_client_scripts,
                own.rerun_islands,
                own.rerun_client_scripts
            );
        }
        allowed
    }

    /// Hand a resolved tick plan to the pipeline. For a plan that makes the
    /// pipeline reload the renderer, the session's preparation hook bundles
    /// first, here, before the pipeline takes its tick/request exclusion;
    /// the pipeline then only adopts the result (issue #4991).
    ///
    /// `discovered` is a refresh the discovery hook already prepared for
    /// this tick (issue #4992); it is adopted in place of a second bundle.
    ///
    /// `prepare_outside_lock` is false while a failed tick's client-script or
    /// island pass is carried and this tick's own changes do not re-run
    /// every carried runner (#5002, [`reruns_every_pending_runner`]). Such a
    /// tick fails at its entry pass, before the reload point, and would
    /// discard the bundle and candidate host prepared for it. Prepare nothing
    /// then: a tick that still fails builds no bundle, as before #4991. A
    /// tick that does re-run every carried runner is the one that may fix
    /// the entry, so it prepares as usual; a tick that recovers without
    /// re-running them reloads through the in-lock
    /// [`BuildContext::reload_renderer`] fallback.
    fn apply_plan(
        &self,
        plan: &RebuildPlan,
        ctx: &BuildContext,
        discovered: Option<crate::PreparedRefresh>,
        prepare_outside_lock: bool,
    ) -> Result<BuildOutcome> {
        let prepared = match (discovered, &self.config.renderer_preparer) {
            (Some(discovered), _) => Some(discovered),
            (None, Some(prepare)) if prepare_outside_lock && plan_reloads_renderer(plan) => {
                prepare(plan)
            }
            _ => None,
        };
        self.pipeline.apply_prepared(plan, ctx, prepared)
    }

    /// Drop the temp-file half of an atomic save (issue #5113, macOS
    /// `sed -i` in #5142). Editors and tools save by writing a sibling temp
    /// file and renaming it over the target (`x.md.tmp~`, `x.md~`,
    /// `.x.md.swp`, GNU `sed -i`'s `sedXXXXXX`, BSD `sed -i`'s
    /// `.!<pid>!<filename>`). The watcher then reports the vanished temp
    /// path as created or removed. Under `content/` it classified as
    /// content, so the tick took the discovery path and rebundled instead
    /// of the in-place edit's content fast path.
    ///
    /// A change is dropped only when all of these hold: it is a `Created` /
    /// `Removed` of an in-root path that no longer exists; the same tick
    /// changes an existing file in the same directory that the temp name
    /// derives from (its name is a prefix of the temp name, the temp name
    /// is GNU `sed` plus six characters, or it is a BSD `.!<pid>!<filename>`
    /// whose filename is that file); and nothing tracks it — no graph node
    /// at or under it, no known content entry or page, no plugin watch
    /// target, no SSR or islands dependency. A source extension (`md`, `ts`,
    /// …) is not a temp, except the BSD form, which keeps the target's
    /// extension. Out-of-root paths (`extraWatchPaths` opts in to any file)
    /// and directories are never dropped.
    fn drop_atomic_save_temp_paths(
        &self,
        changes: Vec<(PathBuf, ChangeKind)>,
    ) -> Vec<(PathBuf, ChangeKind)> {
        const SOURCE_EXTENSIONS: &[&str] = &[
            "md", "mdx", "ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs", "css", "json",
            "toml", "yaml", "yml", "html", "htm",
        ];
        let saved_targets: Vec<PathBuf> = changes
            .iter()
            .filter(|(path, kind)| *kind != ChangeKind::Removed && path.is_file())
            .map(|(path, _)| path.clone())
            .collect();
        // macOS BSD sed -i writes `.!<pid>!<original filename>`, so the temp
        // keeps the target's extension (observed `.!57540!a.md`).
        fn bsd_sed_inplace_name(name: &str) -> Option<&str> {
            let rest = name.strip_prefix(".!")?;
            let (pid, embedded) = rest.split_once('!')?;
            if pid.is_empty()
                || embedded.is_empty()
                || !pid.bytes().all(|byte| byte.is_ascii_digit())
            {
                return None;
            }
            Some(embedded)
        }
        let derives_from_saved_target = |path: &Path| {
            let (Some(dir), Some(name)) =
                (path.parent(), path.file_name().and_then(|n| n.to_str()))
            else {
                return false;
            };
            if let Some(embedded) = bsd_sed_inplace_name(name) {
                return saved_targets.iter().any(|target| {
                    target.parent() == Some(dir)
                        && target.file_name().and_then(|n| n.to_str()) == Some(embedded)
                });
            }
            let bare = name.trim_start_matches('.');
            let sed_temp = name.len() == 9
                && name.starts_with("sed")
                && name[3..].bytes().all(|b| b.is_ascii_alphanumeric());
            saved_targets.iter().any(|target| {
                target.parent() == Some(dir)
                    && target
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|target_name| {
                            sed_temp
                                || (bare.len() > target_name.len() && bare.starts_with(target_name))
                        })
            })
        };
        let is_candidate = |path: &Path, kind: ChangeKind| {
            let bsd_sed = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| bsd_sed_inplace_name(name).is_some());
            let source_extension = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| SOURCE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()));
            matches!(kind, ChangeKind::Created | ChangeKind::Removed)
                && path.starts_with(&self.config.project_root)
                && (bsd_sed || !source_extension)
                && derives_from_saved_target(path)
                && !path.exists()
        };
        if !changes.iter().any(|(p, k)| is_candidate(p, *k)) {
            return changes;
        }
        let graph_paths: Vec<PathBuf> = {
            let graph = self.graph.lock().unwrap_or_else(|p| p.into_inner());
            graph
                .snapshot()
                .into_keys()
                .chain(graph.pages().into_iter().map(PageId::into_path))
                .collect()
        };
        let policy = &self.config.policy;
        let (kept, dropped): (Vec<_>, Vec<_>) = changes.into_iter().partition(|(path, kind)| {
            !is_candidate(path, *kind)
                || graph_paths.iter().any(|known| known.starts_with(path))
                || policy.knows_source_at_or_under(path)
                || policy.is_plugin_watch_target(path)
                || policy.is_ssr_module_dependency(path)
                || policy.is_islands_dependency(path)
        });
        if dev_timing_enabled() && !dropped.is_empty() {
            eprintln!(
                "[zfb-timing] atomic-save temp paths ignored: {:?}",
                dropped.iter().map(|(p, _)| p).collect::<Vec<_>>()
            );
        }
        kept
    }

    /// Kind-aware tick (issue #659 — live watch-ADD discovery).
    ///
    /// Additive sibling of [`tick`]: same plan-fold + resolve + apply
    /// pipeline, but it also threads the per-change [`ChangeKind`] so a
    /// file **created** after dev-server boot can be discovered and
    /// rendered without a restart. The path classification / dirty-page
    /// fold is unchanged — it reuses [`plan_for_changes`] verbatim, so
    /// the known-page EDIT path ([`ChangeKind::Modified`]) behaves exactly
    /// as [`tick`] does. An unregistered page's Modified edit retries
    /// discovery after a failed Created attempt.
    ///
    /// When `discover` is `Some`, the [`ChangeKind::Created`] subset plus
    /// unregistered Modified pages are handed to the hook; any source
    /// [`PageId`]s it returns
    /// are merged into the plan's page set so the new page renders through
    /// the same render→write boundary an edit traverses. The hook is
    /// responsible for the side effects (rebundle / reload-in-place /
    /// graph upsert / route-table rebuild) — see [`DiscoveryHook`].
    ///
    /// `tick`'s public signature is intentionally left untouched (it has
    /// many existing call sites); this is the new, explicit entry point
    /// the dev `run` loop uses.
    pub fn tick_with_kinds(
        &self,
        changes: Vec<(PathBuf, ChangeKind)>,
        ctx: &BuildContext,
        discover: Option<&DiscoveryHook>,
    ) -> Result<Option<BuildOutcome>> {
        begin_tick_epoch();
        let changes = self.drop_atomic_save_temp_paths(changes);
        // Issue #1581 — a `Removed` path is no longer a known collection
        // entry, so forget it (and, for a removed directory, everything
        // beneath it) BEFORE the `Created` normalization below reads the
        // registry. Order is load-bearing: the watcher can batch a `Removed`
        // and a `Created` into the SAME tick, and purging afterwards would
        // let a genuine delete→recreate normalize to `Modified` and skip the
        // discovery regime that must re-establish its routes.
        for (path, kind) in &changes {
            if *kind == ChangeKind::Removed {
                self.config
                    .policy
                    .known_content
                    .remove_path_and_descendants(path);
                self.config
                    .policy
                    .known_pages
                    .remove_path_and_descendants(path);
            }
        }

        // Issue #1058 — normalize a spurious `Created` for an already-known
        // content source back to `Modified`. On a loaded arm64 macOS host,
        // FSEvents coalescing can deliver an in-place edit of an EXISTING
        // file as `Created` (see `zfb_watcher::merge_kind` rule 2). Left as
        // `Created` the change routes through the discovery regime (watch-ADD)
        // instead of the in-place-edit regime, so the lazy path never
        // eager-renders the edited entry's own route, and the strict #958
        // `fan_out_safe` gate below (all-`Modified`) is poisoned — costing
        // the whole tick its eager narrowing and re-stamping every route.
        //
        // "Already known" has TWO sources, and the registry is the load-
        // bearing one (issue #1581):
        //
        // - The session-live collection-entry registry (`known_content`) —
        //   seeded at boot from the collection membership walk and extended
        //   by discovery. This is authoritative.
        // - The dependency graph's reverse edge (`consumers_of` non-empty) —
        //   #1058's original check, kept because a warm PERSISTED graph can
        //   restore Content edges from a previous session. On a COLD boot it
        //   is always empty for a pre-existing entry (the dev server's only
        //   `DepKind::Content` writer is the discovery hook, which fires just
        //   for newly-created files), which is why #1058 alone never fired
        //   for the first edit of any boot-time entry.
        //
        // A genuinely new file is in neither, so it stays `Created` for
        // discovery. Known-ness is read OUTSIDE the graph mutex to keep the
        // two locks uncoupled.
        let known_created: Vec<bool> = changes
            .iter()
            .map(|(path, kind)| {
                *kind == ChangeKind::Created && self.config.policy.is_known_content_entry(path)
            })
            .collect();
        let changes: Vec<(PathBuf, ChangeKind)> = {
            let graph = self.graph.lock().unwrap_or_else(|p| {
                warn!(
                    site = "tick_with_kinds::created_normalize",
                    "graph mutex poisoned, recovering"
                );
                p.into_inner()
            });
            changes
                .into_iter()
                .zip(known_created)
                .map(|((path, kind), known)| {
                    let spurious_created = kind == ChangeKind::Created
                        && (known || graph.consumers_of(&path).is_some_and(|c| !c.is_empty()))
                        && classify_change_with_content_roots(
                            &path,
                            &self.config.project_root,
                            &self.config.policy.content_roots,
                            |p| graph.is_global(p),
                        ) == PathClass::Content;
                    let known_page_created = kind == ChangeKind::Created
                        && self.config.policy.is_known_page_source(&path)
                        && classify_change_with_content_roots(
                            &path,
                            &self.config.project_root,
                            &self.config.policy.content_roots,
                            |p| graph.is_global(p),
                        ) == PathClass::Page;
                    if spurious_created || known_page_created {
                        (path, ChangeKind::Modified)
                    } else {
                        (path, kind)
                    }
                })
                .collect()
        };

        // A page whose first discovery failed is still absent from the last
        // successful route scan. Linux commonly reports the correcting
        // in-place write as Modified, so it must retry discovery just as a
        // Created would. Membership is the oracle even when a warm graph
        // still has a consumer for the path. Snapshot it outside the graph
        // lock; neither lock is held while calling the discovery hook.
        let unknown_modified_page: Vec<bool> = changes
            .iter()
            .map(|(path, kind)| {
                *kind == ChangeKind::Modified && !self.config.policy.is_known_page_source(path)
            })
            .collect();
        let rediscover_modified: Vec<PathBuf> =
            if discover.is_some() && unknown_modified_page.iter().any(|unknown| *unknown) {
                let graph = self.graph.lock().unwrap_or_else(|p| {
                    warn!(
                        site = "tick_with_kinds::modified_page_discovery",
                        "graph mutex poisoned, recovering"
                    );
                    p.into_inner()
                });
                changes
                    .iter()
                    .zip(unknown_modified_page)
                    .filter(|((path, _), unknown)| {
                        *unknown
                            && classify_change_with_content_roots(
                                path,
                                &self.config.project_root,
                                &self.config.policy.content_roots,
                                |p| graph.is_global(p),
                            ) == PathClass::Page
                    })
                    .map(|((path, _), _)| path.clone())
                    .collect()
            } else {
                Vec::new()
            };

        // Removal: drop graph edges for deleted files before planning and
        // collect the former consumers so they can be added to the plan.
        //
        // Why collect consumers? The deleted file's route must be pruned
        // from disk, and its former consumers must render or re-stale. The
        // refresh that finds the vanished paths runs in the discovery hook
        // when it handles the removal (#4985: outside the pipeline's
        // exclusion, vanished paths carried in `prune_paths`), otherwise in
        // the pipeline's reload_renderer, which only runs when the plan has
        // pages. Folding the former consumers in keeps the tick non-noop
        // even when the deletion is the only change.
        //
        // Why NOT pass the removed path through plan_for_changes? After
        // remove_node even a formerly known path appears unknown, so that
        // would re-render every page on every deletion. Capture the graph's
        // pre-removal knowledge instead: former consumers stay precise, while
        // an unknown Content path needs the normal conservative fallback.
        //
        // Excluding the removed path from plan_for_changes drops only the
        // page-fallback; its sub-pipeline side effects (CSS / islands / SSR
        // reload) are reinstated explicitly below by classifying each removed
        // path — see the `for path in &removed` loop after the plan is built.
        let removed: Vec<PathBuf> = changes
            .iter()
            .filter(|(_, kind)| *kind == ChangeKind::Removed)
            .map(|(p, _)| p.clone())
            .collect();
        let (removed_consumers, unknown_removed_content): (
            std::collections::BTreeSet<PageId>,
            bool,
        ) = {
            if removed.is_empty() {
                (std::collections::BTreeSet::new(), false)
            } else {
                let mut graph = self.graph.lock().unwrap_or_else(|p| {
                    warn!(
                        site = "tick_with_kinds::remove_node",
                        "graph mutex poisoned, recovering"
                    );
                    p.into_inner()
                });
                // Inspect the whole batch before mutating the graph. Removing
                // a page first also removes its outgoing Content edges, so a
                // later content removal must not become spuriously unknown.
                let unknown_content = removed.iter().any(|path| {
                    // A failed provenance reconciliation may have cleared
                    // Content edges before the watcher reports removal. An
                    // empty reverse entry is also unknown (`knows` is false).
                    let class = classify_change_with_content_roots(
                        path,
                        &self.config.project_root,
                        &self.config.policy.content_roots,
                        |p| graph.is_global(p),
                    );
                    let dirty: PageSelection = graph.dirty_pages(path).into();
                    class == PathClass::Content && dirty.is_empty() && !graph.knows(path)
                });
                let mut affected = std::collections::BTreeSet::new();
                for path in &removed {
                    affected.extend(graph.remove_node(path));
                }
                (affected, unknown_content)
            }
        };

        // Exclude removed paths from plan_for_changes: after remove_node the
        // path has no consumers. Passing it through plan_for_changes would
        // trigger the cold-start All-fallback ("unknown file → rebuild all")
        // even for formerly known paths. The pre-removal graph state above
        // decides whether the removed Content path needs that fallback.
        let plan_paths: Vec<PathBuf> = changes
            .iter()
            .filter(|(_, kind)| *kind != ChangeKind::Removed)
            .map(|(p, _)| p.clone())
            .collect();
        // #5002 — take the failed-tick carry before the discovery hook, so
        // the hook and the edit preparer can both be told not to prepare
        // while a carried entry runner would fail this tick. It is merged
        // into the plan at the same point as before (ahead of the no-op
        // check and the content narrowing); every return between here and
        // that merge must hand it back with `defer_failed_tick`.
        let modified: Vec<PathBuf> = changes
            .iter()
            .filter(|(_, kind)| *kind == ChangeKind::Modified)
            .map(|(p, _)| p.clone())
            .collect();
        let carry = self.pipeline.take_failed_tick_carry();
        let prepare_outside_lock =
            self.may_prepare_outside_lock(&carry, &plan_paths, &modified, &removed);

        // Discovery runs before the plan fold: the hook's preparation
        // upserts the new routes' `Module` edges into the graph
        // (`populate_module_edges`), so a newly-created page folds as a
        // known page instead of an unknown one that selects every page. The
        // discovered page ids also survive when the path-only fold would
        // have produced an empty/no-op plan (a brand-new content file has no
        // reverse edge yet, exactly the #659 symptom).
        let mut discovery_error = None;
        let mut deferred_creations: Vec<PathBuf> = Vec::new();
        let discovered: DiscoveryOutcome = match discover {
            Some(hook) => {
                let mut created: Vec<PathBuf> = changes
                    .iter()
                    .filter(|(_, kind)| *kind == ChangeKind::Created)
                    .map(|(p, _)| p.clone())
                    .collect();
                for path in rediscover_modified {
                    if !created.contains(&path) {
                        created.push(path);
                    }
                }
                // #4985 — removals go to the same pre-pipeline refresh, so a
                // removal's rebundle runs outside the pipeline's exclusion.
                let request = DiscoveryChanges {
                    created,
                    removed: removed.clone(),
                    defer_refresh: !prepare_outside_lock,
                };
                if request.is_empty() {
                    DiscoveryOutcome::default()
                } else {
                    if dev_timing_enabled() {
                        if request.removed.is_empty() {
                            eprintln!("[zfb-timing] discovery: created={:?}", request.created);
                        } else {
                            eprintln!(
                                "[zfb-timing] discovery: created={:?} removed={:?}",
                                request.created, request.removed
                            );
                        }
                        if request.defer_refresh {
                            eprintln!("[zfb-timing] discovery: defer_refresh (entry-runner carry)");
                        }
                    }
                    let result = hook(&request);
                    if dev_timing_enabled() {
                        match &result {
                            Ok(_) => eprintln!("[zfb-timing] discovery: ok"),
                            // The error itself is the tick's result; echoing it here
                            // would print the user-facing diagnostic twice.
                            Err(_) => {
                                eprintln!("[zfb-timing] discovery: err (reported by the tick)")
                            }
                        }
                    }
                    match result {
                        Ok(outcome) => {
                            if outcome.refresh_deferred {
                                deferred_creations = request.created;
                            }
                            outcome
                        }
                        Err(error) => {
                            discovery_error = Some(error);
                            DiscoveryOutcome::default()
                        }
                    }
                }
            }
            None => DiscoveryOutcome::default(),
        };

        let mut plan = self.plan_for_changes_with(
            plan_paths,
            FoldOptions {
                deferred_creations: &deferred_creations,
                skip_external_hook: false,
                modified: &modified,
            },
        );

        // Fold former consumers of removed files into the plan so the tick
        // is non-noop even when deletion is the only change. This lets
        // reload_renderer fire and prune the now-vanished HTML.
        if !removed_consumers.is_empty() {
            plan.mark_pages(PageSelection::Specific(removed_consumers));
        }
        if unknown_removed_content {
            plan.mark_pages(PageSelection::All);
        }

        // Removed paths are excluded from `plan_for_changes` above (its
        // post-removal All-fallback would be wrong for known deletions), but a removal still
        // has the SAME sub-pipeline side effects as a normal change: a
        // deleted stylesheet must rerun CSS, a deleted islands module must
        // rerun islands, a deleted global file must full-rebuild, and any
        // SSR-relevant source (page / module / content / data) must reload
        // the V8 host so SSR-only routes don't serve stale output (#807).
        // Classify each removed path and apply only those rerun/reload flags
        // — NOT the page fallback, which the pre-removal graph fold already
        // handled. Without this, a deletion-only tick leaves CSS /
        // islands / SSR stale until the next non-removed edit.
        self.fold_removed_paths(&mut plan, &removed);

        // A failed discovery aborts the tick before `apply`, and the caller
        // drops its change set. Hand the tick's CSS work to the pipeline so a
        // coalesced stylesheet edit still reaches the next CSS pass.
        if let Some(error) = discovery_error {
            if plan.rerun_css || !plan.css_changes.is_empty() {
                self.pipeline
                    .defer_css(plan.rerun_css, plan.css_changes.clone());
            }
            // #5002 — the carry taken above has not been merged yet; hand it
            // back first, or a carried selection or runner is lost.
            self.pipeline.defer_failed_tick(carry);
            // #4993 — and its page selection (a removal's former consumers
            // are gone from the graph), its entry runners, and the refresh
            // the failed discovery could not publish.
            self.resolve_all(&mut plan);
            let pages = match &plan.pages {
                PageSelection::Specific(pages) => pages.clone(),
                PageSelection::All => std::collections::BTreeSet::new(),
            };
            self.pipeline.defer_failed_tick(crate::FailedTickCarry {
                pages,
                rerun_islands: plan.rerun_islands,
                rerun_client_scripts: plan.rerun_client_scripts,
                ssr_reload_needed: true,
            });
            return Err(error);
        }

        // #4993 — before the no-op check and the content narrowing below.
        let carry_widened = self.merge_failed_tick_carry(carry, &mut plan);

        // Keep this precise discovery result separate from the plan's
        // `renderer_fresh` flag. The latter may also be set by ordinary
        // pipeline planning, while a successful discovery refresh must force
        // an apply even when no page/path work was otherwise selected.
        let discovery_prepared = discovered.prepared;
        let discovery_refresh_completed =
            discovered.renderer_reloaded || discovery_prepared.is_some();
        if discovered.renderer_reloaded {
            plan.mark_renderer_fresh();
        } else if discovery_prepared.is_some() {
            // The pipeline adopts the prepared refresh at one of its two
            // renderer-reload sites, and both need this flag or a page.
            plan.mark_ssr_reload_needed();
        } else if discovered.refresh_deferred {
            // #5002 — the hook skipped a relevant refresh on our request. The
            // tick fails at its carried entry pass, and the pipeline carries
            // this flag until a tick reaches a reload site. Most created or
            // removed sources already set it through the plan fold, but a
            // path the classifier calls Unclassified (a created directory, a
            // file under an out-of-root collection root) is refreshed only
            // by the hook.
            plan.mark_ssr_reload_needed();
        }
        if !discovered.pages.is_empty() {
            let set: std::collections::BTreeSet<PageId> = discovered.pages.into_iter().collect();
            plan.mark_pages(PageSelection::Specific(set));
        }
        // Thread vanished output paths from the discovery refresh into
        // the plan's prune list (issue #804 — P2). The discovery hook
        // sets `renderer_fresh`, so the pipeline skips `reload_renderer`
        // and would otherwise miss these vanished paths entirely.
        if !discovered.vanished_output_paths.is_empty() {
            plan.add_prune_paths(discovered.vanished_output_paths);
        }

        // Content-narrowing hint (issues #958 / #1058). Classify each
        // change once (content vs not) under a single graph lock; the
        // classifier runs with the same config `plan_for_changes` uses, so
        // the hint can never disagree with the plan fold.
        let content_flags: Vec<bool> = {
            let graph = self.graph.lock().unwrap_or_else(|p| {
                warn!(
                    site = "tick_with_kinds::content_narrowing",
                    "graph mutex poisoned, recovering"
                );
                p.into_inner()
            });
            changes
                .iter()
                .map(|(path, _)| {
                    classify_change_with_content_roots(
                        path,
                        &self.config.project_root,
                        &self.config.policy.content_roots,
                        |p| graph.is_global(p),
                    ) == PathClass::Content
                })
                .collect()
        };

        // Strict #958 gate (`fan_out_safe`): the tick consists EXCLUSIVELY
        // of in-place `Modified` edits to content files. The eager fan-out
        // narrowing requires this — a mixed tick (Created/Removed/Global/
        // module change) can affect every page, so narrowing it would
        // under-render (fallback G1).
        let modified_only_content = !changes.is_empty()
            && changes
                .iter()
                .zip(&content_flags)
                .all(|((_, kind), is_content)| *kind == ChangeKind::Modified && *is_content);

        // Permissive lazy eager basis (issue #1058): content files edited as
        // `Modified` OR `Created`. `Created` is included because under
        // FSEvents coalescing on a loaded arm64 macOS host an in-place edit
        // of an EXISTING file can arrive as `Created` (see
        // `zfb_watcher::merge_kind` rule 2), which would otherwise defeat
        // the all-`Modified` gate and drop the eager render. Brand-new files
        // are also `Created`+content but carry no routes yet, so the
        // downstream route-table match renders nothing eager for them
        // (discovery owns new routes). `Removed` content is excluded (prune
        // regime).
        let edited_content: Vec<PathBuf> = changes
            .iter()
            .zip(&content_flags)
            .filter(|((_, kind), is_content)| {
                **is_content && matches!(kind, ChangeKind::Modified | ChangeKind::Created)
            })
            .map(|((path, _), _)| path.clone())
            .collect();

        if !edited_content.is_empty() && !plan.pages.is_empty() {
            plan.content_narrowing = Some(crate::plan::ContentNarrowing {
                changed_content: edited_content,
                // Issue #2190 — a plugin `watchFiles` target that is itself
                // under a collection root classifies `PathClass::Content`,
                // so a Modified-only tick touching it would otherwise set
                // `fan_out_safe: true` and narrow fan-out to that file's OWN
                // routes, undoing the `PageSelection::All` invalidation that
                // virtual-module consumer pages rely on. Reuse
                // `pre_tick_refresh_applies` verbatim (same predicate that
                // gates the pre-tick loader refresh) so "refresh ran this
                // tick" and "narrowing off this tick" cannot drift apart.
                // G6: a tick the discovery hook refreshes has a created or
                // removed file, so its fan-out is not safe to narrow. The
                // pipeline clears this for `renderer_fresh`; a refresh it
                // adopts itself arrives without that flag.
                // #4993: carried pages and a carried refresh are not the
                // edited entries' own routes.
                fan_out_safe: modified_only_content
                    && !pre_tick_refresh_applies(&self.config.policy, &changes)
                    && discovery_prepared.is_none()
                    && !carry_widened,
            });
        }

        // `ZFB_DEV_TIMING=1` — surface the per-tick change kinds and the
        // resulting narrowing decision (issue #1058, extending the #1028
        // tick-class instrumentation). On a loaded arm64 macOS host an
        // in-place content edit can arrive as `Created` (FSEvents coalescing,
        // see `zfb_watcher::merge_kind` rule 2), which fails the all-`Modified`
        // `modified_only_content` gate → no narrowing → the lazy path marks the
        // route stale instead of eager-rendering it (the dropped eager render
        // #1058 is about). A `narrowing=false` line whose kinds include a
        // `Created` for an already-known content file is the smoking gun.
        // Behind the existing flag so the hot path keeps zero overhead.
        if dev_timing_enabled() {
            let kinds: Vec<String> = changes
                .iter()
                .map(|(p, k)| {
                    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("?");
                    format!("{name}:{k:?}")
                })
                .collect();
            eprintln!(
                "[zfb-timing] tick(): kinds=[{}] eager_hint={} fan_out_safe={}",
                kinds.join(", "),
                plan.content_narrowing.is_some(),
                plan.content_narrowing
                    .as_ref()
                    .is_some_and(|n| n.fan_out_safe)
            );
        }

        if plan.is_noop() && !discovery_refresh_completed {
            return Ok(None);
        }
        self.resolve_all(&mut plan);
        if plan.pages.is_empty()
            && !plan.rerun_css
            && !plan.rerun_islands
            && !plan.rerun_client_scripts
            && !plan.ssr_reload_needed
            && plan.prune_paths.is_empty()
            && !discovery_refresh_completed
        {
            return Ok(None);
        }
        let outcome = self.apply_plan(&plan, ctx, discovery_prepared, prepare_outside_lock)?;
        Ok(Some(outcome))
    }

    /// Apply each removed path's sub-pipeline side effects to `plan`: the
    /// CSS, islands, client-script, SSR-reload and plugin-watch flags a
    /// normal change of the same path would set, without its page fallback
    /// (the pre-removal graph fold selects the pages). Also used for the
    /// #5002 carry decision's separate fold.
    fn fold_removed_paths(&self, plan: &mut RebuildPlan, removed: &[PathBuf]) {
        for path in removed {
            if self.config.policy.refresh_browser_graph {
                plan.mark_islands();
                plan.mark_ssr_reload_needed();
            }
            // Keep removals separate from upserts: a path can occur in both
            // sets, and a removed directory can contain a recreated file.
            plan.css_changes.record_removal(path.clone());
            if self.config.policy.is_css_manifest(path)
                || is_css_config_path(&self.config.project_root, path)
            {
                plan.mark_css();
            }
            let class = {
                let graph = self.graph.lock().unwrap_or_else(|p| {
                    warn!(
                        site = "tick_with_kinds::classify_removed",
                        "graph mutex poisoned, recovering"
                    );
                    p.into_inner()
                });
                classify_change_with_content_roots(
                    path,
                    &self.config.project_root,
                    &self.config.policy.content_roots,
                    |p| graph.is_global(p),
                )
            };
            match class {
                PathClass::Global => {
                    // A deleted global file invalidates everything. Mirror
                    // `RebuildPlan::full_rebuild`'s sub-pipeline flags; pages
                    // come from `resolve_all` over the (post-removal) graph.
                    plan.mark_pages(PageSelection::All);
                    plan.mark_css();
                    plan.mark_islands();
                    plan.mark_ssr_reload_needed();
                }
                PathClass::Page | PathClass::Module | PathClass::Content | PathClass::Data => {
                    plan.mark_ssr_reload_needed();
                    if is_islands_scan_input(&self.config.policy, class, path) {
                        plan.mark_islands();
                    }
                }
                PathClass::Style => {
                    plan.mark_css();
                }
                PathClass::External => {
                    plan.mark_ssr_reload_needed();
                }
                PathClass::Asset | PathClass::Unclassified => {}
            }
            // #3316: an in-root source removal must reach the CSS runner
            // on this tick. Its change hints alone do not request a pass,
            // and a later unrelated pass cannot recover this owner's removal.
            // Include source directories (classified by their root segment),
            // without relying on metadata for a path that no longer exists.
            // Page selection remains the precise former-consumer set above.
            if path.starts_with(&self.config.project_root)
                && matches!(
                    class,
                    PathClass::Page | PathClass::Module | PathClass::Content
                )
            {
                plan.mark_css();
            }
            // #1819/#2077: sibling removals use the existing class-agnostic
            // mirror claim and infra-directory exclusions. The in-root rule
            // above must not widen those external claims.
            if self.path_under_css_mirror_root(path) {
                plan.mark_css();
            }
            if self.config.policy.is_islands_dependency(path) {
                plan.mark_islands();
            }
            if self.config.policy.is_client_script_candidate(path)
                || self.config.policy.is_client_script_raw_target(path)
                || self.config.policy.is_client_script_worker_target(path)
                || self.config.policy.is_client_script_sibling_target(path)
            {
                plan.mark_client_scripts();
            }
            // Issue #2181 — a removed path never reaches
            // `plan_for_changes`'s plugin-watch handling (the `plan_paths`
            // filter above excludes every `Removed` change to keep the
            // All-fallback away from deletions), yet the pre-tick refresh
            // gate IS kind-agnostic, so the loader is re-invoked for a
            // deleted watch file too: one that intentionally handles a
            // missing optional file publishes fallback source into the
            // shared store, and without this nothing rebuilds the consumers
            // that read it — the fallback is published but never shipped.
            // `removed_consumers` cannot cover the pages either (an
            // edge-less watch file has none). See
            // [`Self::apply_plugin_watch_invalidation`].
            self.apply_plugin_watch_invalidation(plan, path);
            // Issue #3162 — a deleted SSR module dependency changes what the
            // SSR bundle resolves, whatever the path classifies as; its
            // former consumers are already in `removed_consumers`. The
            // registry keeps the path until the next successful bundle
            // republishes, so its parent stays watched for a recreate.
            if self.config.policy.is_ssr_module_dependency(path) {
                plan.mark_ssr_reload_needed();
            }
        }
    }

    /// Eager initial render of **every** page in the graph, run once at
    /// dev-server boot before the watcher loop and before the server
    /// starts accepting requests.
    ///
    /// `run()` is purely watcher-driven: it only renders a page after a
    /// file-change event. Without this call the dev pipeline never
    /// populates `.zfb-build/dev-pages/` until the user edits a file, so
    /// a fresh `zfb dev` 404s every route until the first edit (zfb#642 /
    /// #644). `zfb build` was unaffected because it never goes through
    /// the orchestrator at all.
    ///
    /// Pages-only by design: in dev, CSS is bundled eagerly at boot (the
    /// #494 wiring), and the islands bundle is produced out-of-band by the
    /// deferred boot task (the #377 / #1170 wiring — no longer before the
    /// orchestrator, but it never flows through this `apply` either), so
    /// re-running those sub-pipelines here would be redundant work. We force
    /// `PageSelection::All` (not a change-derived plan) so the result does
    /// not depend on the graph's reverse-edge state — the seeded page nodes
    /// are enough.
    ///
    /// Returns `Ok(None)` only when the graph has zero pages (nothing to
    /// render); otherwise `Ok(Some(outcome))` whose `pages_rendered`
    /// count the caller checks to detect a silent zero-page render.
    pub fn initial_build(&self, ctx: &BuildContext) -> Result<Option<BuildOutcome>> {
        let mut plan = RebuildPlan::empty();
        plan.mark_pages(PageSelection::All);
        // The dev renderer's page bundle is built eagerly at boot
        // (`boot_dev_renderer`, before the bind) — the renderer is already
        // bound to a fresh bundle, so the pipeline must not re-bundle it
        // again for the initial render. (This is the V8 page bundle, distinct
        // from the islands bundle, which the deferred boot task builds
        // out-of-band — issue #1170.)
        plan.mark_renderer_fresh();
        self.resolve_all(&mut plan);
        if plan.pages.is_empty() {
            return Ok(None);
        }
        let outcome = self.pipeline.apply(&plan, ctx)?;
        Ok(Some(outcome))
    }

    /// Long-running dev loop: spawn a watcher, drain change events, and
    /// invoke the pipeline once per debounced burst.
    ///
    /// `on_outcome` is called after every non-noop tick — typically the
    /// dev preview server uses this to push a websocket reload signal.
    ///
    /// `discover` is the live watch-ADD discovery hook (issue #659).
    /// `None` keeps the legacy behaviour (a file created after boot 404s
    /// until restart); the `zfb dev` command passes `Some(..)` so a
    /// brand-new content file is rebundled + rediscovered in place. The
    /// hook only ever sees [`ChangeKind::Created`] paths, so the edit
    /// path is unaffected.
    ///
    /// Thin wrapper over [`run_with_boot`](Self::run_with_boot) with no
    /// boot hook — i.e. the legacy "watcher-driven only" behaviour, kept
    /// for callers (mostly tests) that drive a render through file-change
    /// events rather than an eager boot render.
    pub async fn run<F>(
        self,
        ctx: BuildContext,
        discover: Option<DiscoveryHook>,
        on_outcome: F,
    ) -> Result<()>
    where
        F: FnMut(&BuildOutcome) + Send + 'static,
        P: 'static,
    {
        self.run_with_boot(
            ctx,
            discover,
            on_outcome,
            None::<fn(&BuildOrchestrator<P>, &BuildContext) -> Option<BuildOutcome>>,
        )
        .await
    }

    /// [`run`](Self::run), but with a one-shot `boot` hook that runs
    /// AFTER the watcher's OS-level `watch()` is registered yet BEFORE the
    /// drain loop begins (issue #1166 startup-race fixes).
    ///
    /// Two startup races this ordering closes:
    ///
    /// 1. **Missed-edit window (Finding 2).** Before this, the dev command
    ///    ran its eager boot render and only THEN called `run`, which
    ///    registered the notify watch. A source edit saved in that window
    ///    was observed by nobody — `notify` was not yet watching — so the
    ///    dev server kept serving pre-save output until the *next* FS event.
    ///    Registering `watch()` first means `notify` buffers any event from
    ///    the boot-render window into its channel; the drain loop below
    ///    picks it up on its first `recv()` and re-renders the edited route.
    ///    The boot render writes only to the dev HTML root (NOT a watched
    ///    source root), so it cannot trigger a spurious self-tick — there is
    ///    no boot-vs-watcher double-render of the same routes from the boot
    ///    render's own writes. A *genuine* edit in the window does render
    ///    twice (boot render of all pages, then the watcher tick for the
    ///    edited route) — which is correct: the second render carries the
    ///    new bytes and is the authoritative result.
    ///
    /// 2. **Reload-after-boot-render (Finding 1).** The boot render's
    ///    outcome is fed through the SAME `on_outcome` path as a watcher
    ///    tick, so a browser that requested a route during the pre-render
    ///    window (and received the dev 404 page, which carries the
    ///    live-reload script) auto-refreshes the instant the eager render
    ///    lands. Returning `None` from `boot` (e.g. boot-lazy, which renders
    ///    on first request) broadcasts nothing.
    pub async fn run_with_boot<F, B>(
        self,
        ctx: BuildContext,
        discover: Option<DiscoveryHook>,
        on_outcome: F,
        boot: Option<B>,
    ) -> Result<()>
    where
        F: FnMut(&BuildOutcome) + Send + 'static,
        B: FnOnce(&BuildOrchestrator<P>, &BuildContext) -> Option<BuildOutcome>,
        P: 'static,
    {
        let (watcher, rx) = Watcher::start_with_options(
            &self.config.project_root,
            self.config.watch_roots.iter().map(|p| p.as_path()),
            self.config.extra_watch_paths.iter().map(|p| p.as_path()),
            watch_options_for(&self.config),
        )?;

        info!(
            project_root = %self.config.project_root.display(),
            "build orchestrator running"
        );

        self.run_drain_loop(ctx, discover, on_outcome, boot, watcher, rx)
            .await
    }

    /// The drain loop proper, extracted from [`run_with_boot`](Self::run_with_boot)
    /// (issue #2253) so tests can drive it with a synthetic, test-owned
    /// `Change` channel instead of real filesystem events reaching a real
    /// `Watcher`'s own channel, while still exercising this exact loop body.
    /// `watcher` and `rx` are already constructed — `run_with_boot` is the
    /// only production caller, and it always pairs a freshly booted
    /// `Watcher::start_with_options` with its own receiver.
    async fn run_drain_loop<F, B, R>(
        self,
        ctx: BuildContext,
        discover: Option<DiscoveryHook>,
        mut on_outcome: F,
        boot: Option<B>,
        mut watcher: R,
        mut rx: tokio::sync::mpsc::Receiver<Change>,
    ) -> Result<()>
    where
        F: FnMut(&BuildOutcome) + Send + 'static,
        B: FnOnce(&BuildOrchestrator<P>, &BuildContext) -> Option<BuildOutcome>,
        P: 'static,
        R: DynamicWatchRegistrar,
    {
        // Issue #3179 — register whatever the registry already holds BEFORE
        // the boot hook. On the eager path the dev command replays the boot
        // bundle's SSR module dependencies into the registry before this
        // orchestrator exists, and the boot hook then runs the whole eager
        // render; without this call a boot-imported dependency outside the
        // recursive roots would go unwatched for that entire window (the
        // retired #1284 D4 extras used to cover it).
        register_dynamic_dependency_watches(
            &mut watcher,
            &self.config.project_root,
            &self.config.policy,
            &self.config.css_mirror_skip_dir_names,
        );
        // Issues #3190 / #3201 — the watcher itself was only just started, so
        // an edit to ANY dependency an eager boot pass read may predate it.
        let mut pending = unobserved_dependency_edits(&self.config.policy, |_| true);
        // Boot hook — runs with the watch already registered (so any edit
        // saved during it is buffered by notify and drained by the loop
        // below) but before the loop consumes events. Its outcome, if any,
        // is broadcast through the same `on_outcome` path a watcher tick
        // uses so early clients auto-refresh once the eager render lands.
        if let Some(boot) = boot {
            if let Some(outcome) = boot(&self, &ctx) {
                on_outcome(&outcome);
            }
        }
        // The eager boot browser passes may discover islands, client raw
        // targets, or client-script worker dependencies outside the configured
        // source roots. Register each dependency's parent now so edits,
        // deletes, and recreations enter the same watcher channel. The
        // registry exposes the last successful closures, so a transient failed
        // rebuild never drops recovery watches.
        let newly_watched = register_dynamic_dependency_watches(
            &mut watcher,
            &self.config.project_root,
            &self.config.policy,
            &self.config.css_mirror_skip_dir_names,
        );
        pending.extend(unobserved_edits_under(&self.config.policy, &newly_watched));
        let mut boot_root_files = BootRootFiles::listing(&watcher.boot_root_paths());
        pending.extend(boot_root_files.changes_in_armed(&watcher.refresh_boot_roots()));

        // Process-test rendezvous after boot publication and watch registration.
        // The channel can accept real deliveries, but no tick can inspect the
        // filesystem or refresh the graph before the test releases this gate.
        #[cfg(unix)]
        if let Some(path) = std::env::var_os("ZFB_DEV_TEST_FIRST_DRAIN_GATE") {
            use tokio::io::AsyncReadExt;
            tokio::time::timeout(Duration::from_secs(60), async {
                let mut gate = tokio::net::UnixStream::connect(Path::new(&path)).await?;
                anyhow::ensure!(gate.read_u8().await? == b'G', "invalid first-drain release");
                Ok::<(), anyhow::Error>(())
            })
            .await??;
        }

        // Deterministic fault-injection knobs (issue #2100, Dev Supervision
        // epic #2099 Sub #2100). Both are read here — AFTER the boot hook
        // has completed and the post-boot watch registration above has run
        // — never earlier, so a slow boot can never make either fault fire
        // before the watcher has performed its live handshake. See
        // `orch_panic_on_tick_armed` / `orch_stop_ms_decision` for the pure
        // parse/decision logic and the exact marker-line wording.
        // Opt-in process-test seam for the macOS FSEvents Created shape.
        // Match one exact source path and never rewrite Removed, so genuine
        // deletion invalidation and every other watcher input stay intact.
        let force_created_page = std::env::var_os("ZFB_DEV_TEST_FORCE_CREATED_FOR_PAGE_SOURCE")
            .map(|path| forced_created_match_key(Path::new(&path)));
        let panic_on_tick_armed = orch_panic_on_tick_armed(
            std::env::var("ZFB_DEV_TEST_ORCH_PANIC_ON_TICK")
                .ok()
                .as_deref(),
        );
        if panic_on_tick_armed {
            eprintln!("[zfb-timing] fault armed: ZFB_DEV_TEST_ORCH_PANIC_ON_TICK");
        }
        let stop_deadline = orch_stop_ms_decision(
            std::env::var("ZFB_DEV_TEST_ORCH_STOP_MS").ok().as_deref(),
        )
        .map(|ms| {
            eprintln!("[zfb-timing] fault armed: ZFB_DEV_TEST_ORCH_STOP_MS {ms}ms");
            tokio::time::Instant::now() + Duration::from_millis(ms)
        });
        let stop_file = std::env::var_os("ZFB_DEV_TEST_ORCH_STOP_FILE").map(PathBuf::from);
        if stop_file.is_some() {
            eprintln!("[zfb-timing] fault armed: ZFB_DEV_TEST_ORCH_STOP_FILE");
        }

        // Drain loop: wait for the first event, then drain everything
        // currently in the channel so we coalesce concurrent bursts
        // into one tick.
        //
        // Each tick runs seconds of blocking work — esbuild bundling, V8
        // rendering, file IO (issue #903). Running it inline would pin a
        // tokio worker thread for the whole tick, starving the dev
        // server's request handling. `spawn_blocking` moves the tick onto
        // tokio's dedicated blocking pool instead.
        //
        // `spawn_blocking` was chosen over `block_in_place` because
        // (a) `block_in_place` panics on a current-thread runtime, and
        // while `zfb dev` runs on the default multi-thread `#[tokio::main]`
        // runtime, library tests drive this loop from plain
        // `#[tokio::test]` (current-thread flavor); and (b) it leaves the
        // calling worker free to keep polling other tasks. The blocking
        // closure must be `'static`, so it cannot borrow loop state — the
        // orchestrator, build context, and discovery hook are moved into
        // the closure and handed back alongside the tick result every
        // iteration (hence the `P: 'static` bound on this method).
        let mut this = self;
        let mut ctx = ctx;
        let mut discover = discover;
        let native_bundle_gate = std::env::var_os("ZFB_DEV_TEST_NATIVE_BUNDLE_GATE");
        // Test-only tick boundaries and idle marker: a process test fences
        // its edits on these (ticks run one after another) or waits for the
        // loop to go idle, instead of waiting out a quiet window.
        let tick_log = std::env::var_os("ZFB_DEV_TEST_TICK_LOG").is_some();
        let mut handoff_intake_id = 0u64;
        loop {
            // Synthesized edits (issue #3190) go first, without waiting for
            // an event that will never come.
            let mut batch: Vec<Change> = std::mem::take(&mut pending);
            if batch.is_empty() {
                if tick_log && rx.is_empty() {
                    eprintln!("[zfb-test] idle");
                }
                match recv_with_stop_deadline(&mut rx, stop_deadline, stop_file.as_deref()).await {
                    Some(first) => batch.push(first),
                    None => break,
                }
            }
            while let Ok(c) = rx.try_recv() {
                batch.push(c);
            }

            if let Some(gate) = &native_bundle_gate {
                arm_requested_bundle_gate(Path::new(gate), &batch)?;
            }
            if dev_timing_enabled() {
                handoff_intake_id = handoff_intake_id.wrapping_add(1);
                let mut watcher_batches: BTreeMap<u64, (usize, usize)> = BTreeMap::new();
                for change in &batch {
                    if change.handoff_batch_id != 0 {
                        let entry = watcher_batches
                            .entry(change.handoff_batch_id)
                            .or_insert((change.handoff_batch_size, 0));
                        entry.1 += 1;
                    }
                }
                for (batch_id, (batch_size, received)) in watcher_batches {
                    eprintln!(
                        "[zfb-timing] orchestrator handoff: intake_id={handoff_intake_id} \
                         batch_id={batch_id} batch_size={batch_size} received={received} \
                         intake_size={}",
                        batch.len()
                    );
                }
                let paths = batch
                    .iter()
                    .map(|change| format!("{}:{:?}", change.path.display(), change.kind))
                    .collect::<Vec<_>>()
                    .join(", ");
                eprintln!("[zfb-timing] intake paths: {paths}");
            }

            let changes: Vec<(PathBuf, ChangeKind)> = with_followed_link_paths(
                batch.iter().map(|c| (c.path.clone(), c.kind)).collect(),
                &zfb_types::links::followed_links(),
            );

            // Watch-intake suppression (issue #2345) — applied to the raw
            // batch BEFORE the pre-tick refresh and the tick dispatch, so a
            // suppressed path's event never reaches ANY tick processing
            // (including `tick_with_kinds`'s removed-path fold and the
            // discovery hook). A batch left empty skips its tick entirely —
            // that skip is what lets the dev loop go idle after a CSS pass
            // instead of ticking on the pass's own temp-entry write.
            let unfiltered_len = changes.len();
            let mut changes = retain_unsuppressed_changes(&this.config, changes);
            if let Some(target) = force_created_page.as_ref() {
                for (path, kind) in &mut changes {
                    if forced_created_match_key(path) == *target && *kind != ChangeKind::Removed {
                        if dev_timing_enabled() {
                            eprintln!(
                                "[zfb-timing] test-forced Created: {} (from {kind:?})",
                                path.display()
                            );
                        }
                        *kind = ChangeKind::Created;
                    }
                }
            }
            let suppressed = unfiltered_len - changes.len();
            if suppressed > 0 && dev_timing_enabled() {
                eprintln!("[zfb-timing] intake: suppressed {suppressed} watch event(s)");
            }
            if changes.is_empty() {
                continue;
            }
            if tick_log {
                let paths = changes
                    .iter()
                    .map(|(path, _)| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join("\t");
                eprintln!("[zfb-test] tick start:\t{paths}");
            }
            // These edits are handled by this tick, so the watch-arm
            // reconcile must not report them again later.
            this.config
                .policy
                .note_observed_edits(changes.iter().map(|(path, _)| path.as_path()));

            // Pre-tick plugin refresh (issue #2169) — awaited HERE, before
            // the tick is dispatched to the blocking pool, so the shared
            // virtual-module store already holds the re-invoked loader
            // output when the tick's snapshot-at-use-time consumers read
            // it. Awaited directly (the plugin-host call is async, not
            // blocking work); an `Err` is logged inside the helper and the
            // tick proceeds on the store's last-good memo — a refresh
            // failure must never kill the dev loop. See
            // [`PreTickRefreshHook`] / [`maybe_pre_tick_refresh`].
            let tick_started = Instant::now();
            let tick_paths: Vec<PathBuf> = if this.config.tick_report.is_some() {
                changes.iter().map(|(path, _)| path.clone()).collect()
            } else {
                Vec::new()
            };
            maybe_pre_tick_refresh(&this.config, &changes).await;

            let tick = tokio::task::spawn_blocking(move || {
                // Fault injection (issue #2100): fires INSIDE this
                // spawn_blocking closure, on the thread that would
                // otherwise run `tick_with_kinds`, so the panic takes the
                // exact `resume_unwind` re-raise path below that a genuine
                // tick panic would.
                if panic_on_tick_armed {
                    eprintln!("[zfb-timing] fault fired: ZFB_DEV_TEST_ORCH_PANIC_ON_TICK");
                    panic!("ZFB_DEV_TEST_ORCH_PANIC_ON_TICK fault injection");
                }
                let result = this.tick_with_kinds(changes, &ctx, discover.as_ref());
                (result, this, ctx, discover)
            })
            .await;
            let result = match tick {
                Ok((result, this_back, ctx_back, discover_back)) => {
                    this = this_back;
                    ctx = ctx_back;
                    discover = discover_back;
                    result
                }
                // Before #903 a panic inside the tick unwound straight
                // through `run` on the same thread; resume the panic so
                // caller-observable behaviour is unchanged. The non-panic
                // arm (task cancelled) cannot happen in practice — we
                // never abort the blocking task — but losing the
                // orchestrator state means the loop cannot continue, so
                // surface it as a hard error.
                Err(join_err) => match join_err.try_into_panic() {
                    Ok(payload) => std::panic::resume_unwind(payload),
                    Err(join_err) => {
                        return Err(anyhow::anyhow!(
                            "rebuild tick task failed to rejoin: {join_err}"
                        ));
                    }
                },
            };
            // Successful browser-pipeline ticks atomically replace their
            // dependency closures. Add newly-discovered parents before
            // waiting for the next event; the watcher deduplicates
            // existing/covered paths.
            let newly_watched = register_dynamic_dependency_watches(
                &mut watcher,
                &this.config.project_root,
                &this.config.policy,
                &this.config.css_mirror_skip_dir_names,
            );
            pending = unobserved_edits_under(&this.config.policy, &newly_watched);
            pending.extend(boot_root_files.changes_in_armed(&watcher.refresh_boot_roots()));
            if let (Ok(outcome), Some(hook)) = (&result, this.config.tick_report.as_ref()) {
                hook(&TickReport {
                    changed: &tick_paths,
                    elapsed: tick_started.elapsed(),
                    outcome: outcome.as_ref(),
                });
            }
            match result {
                Ok(Some(outcome)) => on_outcome(&outcome),
                Ok(None) => {
                    debug!("rebuild tick was a no-op");
                }
                Err(e) => {
                    warn!(error = %e, "rebuild tick failed; watcher staying alive");
                    let summary = this.config.tick_failure.as_ref().and_then(|hook| hook(&e));
                    eprintln!(
                        "[zfb] rebuild tick failed; watcher staying alive: {}",
                        summary.unwrap_or_else(|| relative_to_project(
                            &format!("{e:#}"),
                            &this.config.project_root
                        ))
                    );
                }
            }
            if tick_log {
                eprintln!("[zfb-test] tick end");
            }
        }

        // Channel closed = watcher dropped from elsewhere. Returning Ok
        // lets the caller decide whether to re-spawn or exit.
        drop(watcher);
        Ok(())
    }
}

/// The #5002 rule: with a failed tick's island or client-script pass
/// carried, a tick may prepare a renderer refresh outside the pipeline's
/// exclusion only when `own` (the tick's plan before the carry joins it)
/// re-runs every carried runner. True when nothing is carried.
///
/// Under [`crate::GranularityPolicy::refresh_browser_graph`] (what `zfb dev`
/// sets) every change but an in-place edit of a plain stylesheet marks
/// islands, so an islands-only carry prepares there on such a tick: a tick whose islands pass still fails
/// discards its preparation. That is intended; any of those ticks may be
/// the fix. A client-script failure also carries the islands pass it
/// never reached, so it still prepares only on a tick that re-runs client
/// scripts.
fn reruns_every_pending_runner(carry: &crate::FailedTickCarry, own: &RebuildPlan) -> bool {
    (!carry.rerun_islands || own.rerun_islands)
        && (!carry.rerun_client_scripts || own.rerun_client_scripts)
}

/// Mirrors the two renderer-reload call sites of
/// [`crate::DevAssetPipeline`]'s tick: the empty-selection SSR reload and the
/// reload ahead of the render block. Both skip a plan the discovery hook or
/// the boot bundle already refreshed.
fn plan_reloads_renderer(plan: &RebuildPlan) -> bool {
    !plan.renderer_fresh && (plan.ssr_reload_needed || !plan.pages.is_empty())
}

/// The test requests a barrier for one intake path. Only the matching tick
/// may arm the native bundle barrier; a preceding article refresh may still
/// be bundling after its last-good response has become visible.
fn arm_requested_bundle_gate(gate: &Path, batch: &[Change]) -> std::io::Result<()> {
    let [change] = batch else { return Ok(()) };
    let request = gate.with_extension("request");
    let target = match std::fs::read_to_string(&request) {
        Ok(target) => target,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if change.path == Path::new(&target) {
        std::fs::rename(request, gate)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::BuildOutcome;
    use std::collections::BTreeSet;
    use std::path::PathBuf;
    use zfb_graph::{DepKind, PageDeps, PageId};

    /// cli-4: the failed-tick line names files relative to the project, in
    /// every spelling of the root a message can carry.
    #[test]
    fn tick_failure_paths_are_relative_to_the_project() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let message = format!(
            "could not resolve {}/styles/global.css from {}",
            root.display(),
            root.display()
        );
        assert_eq!(
            relative_to_project(&message, root),
            "could not resolve styles/global.css from ."
        );
        let verbatim = Path::new(r"\\?\C:\site");
        assert_eq!(
            relative_to_project(
                r"error in \\?\C:\site\pages\a.tsx and C:\site\styles\b.css",
                verbatim
            ),
            r"error in pages\a.tsx and styles\b.css"
        );
    }

    /// #5279: an edit at a link target is also reported at the link path.
    #[test]
    fn an_edit_at_a_link_target_is_reported_at_the_link() {
        let links = vec![(
            PathBuf::from("/p/content/posts/a.md"),
            PathBuf::from("/p/drafts/a.md"),
        )];
        let changes = with_followed_link_paths(
            vec![
                (PathBuf::from("/p/drafts/a.md"), ChangeKind::Modified),
                (PathBuf::from("/p/pages/x.tsx"), ChangeKind::Modified),
            ],
            &links,
        );
        assert_eq!(
            changes,
            vec![
                (PathBuf::from("/p/drafts/a.md"), ChangeKind::Modified),
                (PathBuf::from("/p/pages/x.tsx"), ChangeKind::Modified),
                (PathBuf::from("/p/content/posts/a.md"), ChangeKind::Modified),
            ]
        );
        assert_eq!(with_followed_link_paths(Vec::new(), &links), Vec::new());
    }

    /// R4 (#5279): every file of a boot root armed late is reported as
    /// created, except hidden folders and `node_modules`.
    #[test]
    fn an_armed_boot_root_reports_its_files_as_created() {
        let tmp = tempfile::tempdir().unwrap();
        let pages = tmp.path().join("pages");
        std::fs::create_dir_all(pages.join("blog")).unwrap();
        std::fs::create_dir_all(pages.join(".git")).unwrap();
        std::fs::create_dir_all(pages.join("node_modules/x")).unwrap();
        std::fs::write(pages.join("index.tsx"), "").unwrap();
        std::fs::write(pages.join("blog/post.tsx"), "").unwrap();
        std::fs::write(pages.join(".git/HEAD"), "").unwrap();
        std::fs::write(pages.join("node_modules/x/index.js"), "").unwrap();
        let mut changes: Vec<(PathBuf, ChangeKind)> = BootRootFiles::default()
            .changes_in_armed(std::slice::from_ref(&pages))
            .into_iter()
            .map(|change| (change.path, change.kind))
            .collect();
        changes.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            changes,
            vec![
                (pages.join("blog/post.tsx"), ChangeKind::Created),
                (pages.join("index.tsx"), ChangeKind::Created),
            ]
        );
        assert!(BootRootFiles::default().changes_in_armed(&[]).is_empty());
    }

    /// R4 (#5279): a root replaced by a folder that lacks a file reports
    /// that file as removed; renaming the old folder away sent no per-file
    /// removal, so the page would otherwise keep being served.
    #[test]
    fn a_replaced_boot_root_reports_its_missing_files_as_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let pages = tmp.path().join("pages");
        std::fs::create_dir_all(&pages).unwrap();
        std::fs::write(pages.join("a.tsx"), "").unwrap();
        std::fs::write(pages.join("b.tsx"), "").unwrap();
        let mut files = BootRootFiles::listing(std::slice::from_ref(&pages));

        std::fs::rename(&pages, tmp.path().join("pages-old")).unwrap();
        std::fs::create_dir_all(&pages).unwrap();
        std::fs::write(pages.join("a.tsx"), "").unwrap();
        let mut changes: Vec<(PathBuf, ChangeKind)> = files
            .changes_in_armed(std::slice::from_ref(&pages))
            .into_iter()
            .map(|change| (change.path, change.kind))
            .collect();
        changes.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            changes,
            vec![
                (pages.join("a.tsx"), ChangeKind::Created),
                (pages.join("b.tsx"), ChangeKind::Removed),
            ]
        );

        // The listing is updated: b.tsx is not reported again.
        let again = files.changes_in_armed(std::slice::from_ref(&pages));
        assert!(again
            .iter()
            .all(|change| change.kind == ChangeKind::Created));
    }

    #[test]
    fn bundle_gate_skips_prior_article_tick_and_requires_requested_intake_alone() {
        let dir = tempfile::tempdir().unwrap();
        let gate = dir.path().join("bundle-gate");
        let request = gate.with_extension("request");
        let article = Change::new("content/articles/b.md".into(), ChangeKind::Modified);
        for path in ["data/handshake-probe.json", "styles/global.css"] {
            let target = Change::new(path.into(), ChangeKind::Modified);
            std::fs::write(&request, path).unwrap();
            arm_requested_bundle_gate(&gate, std::slice::from_ref(&article)).unwrap();
            assert!(!gate.exists());
            arm_requested_bundle_gate(&gate, &[article.clone(), target.clone()]).unwrap();
            assert!(!gate.exists());
            arm_requested_bundle_gate(&gate, &[target]).unwrap();
            assert_eq!(std::fs::read_to_string(&gate).unwrap(), path);
            assert!(!request.exists());
            std::fs::remove_file(&gate).unwrap();
        }
    }

    /// Test pipeline that records what it was asked to do.
    #[derive(Debug, Default, Clone)]
    struct CountingPipeline {
        applies: Arc<Mutex<Vec<RebuildPlan>>>,
    }

    impl AssetPipeline for CountingPipeline {
        fn apply(&self, plan: &RebuildPlan, _ctx: &BuildContext) -> Result<BuildOutcome> {
            self.applies.lock().unwrap().push(plan.clone());
            Ok(BuildOutcome::default())
        }
    }

    fn pid(s: &str) -> PageId {
        PageId::new(PathBuf::from(s))
    }

    fn make_graph() -> Arc<Mutex<DependencyGraph>> {
        let mut g = DependencyGraph::new();
        g.upsert(PageDeps::new(
            pid("/proj/pages/a.tsx"),
            vec![(
                PathBuf::from("/proj/components/Header.tsx"),
                DepKind::Module,
            )],
        ));
        g.upsert(PageDeps::new(
            pid("/proj/pages/b.tsx"),
            vec![(
                PathBuf::from("/proj/components/Header.tsx"),
                DepKind::Module,
            )],
        ));
        g.upsert(PageDeps::new(
            pid("/proj/pages/c.tsx"),
            vec![(PathBuf::from("/proj/content/post.md"), DepKind::Content)],
        ));
        g.mark_global(PathBuf::from("/proj/zfb.config.ts"));
        Arc::new(Mutex::new(g))
    }

    #[derive(Default)]
    struct DeferringPipeline {
        applies: Mutex<usize>,
        deferred: Mutex<Vec<(bool, crate::CssChangeSet)>>,
    }

    impl AssetPipeline for DeferringPipeline {
        fn apply(&self, _plan: &RebuildPlan, _ctx: &BuildContext) -> Result<BuildOutcome> {
            *self.applies.lock().unwrap() += 1;
            Ok(BuildOutcome::default())
        }

        fn defer_css(&self, rerun_css: bool, changes: crate::CssChangeSet) {
            self.deferred.lock().unwrap().push((rerun_css, changes));
        }
    }

    #[test]
    fn failed_discovery_defers_the_ticks_css_work_to_the_pipeline() {
        let orch = make_orch(DeferringPipeline::default());
        let stylesheet = PathBuf::from("/proj/styles/global.css");
        let created = PathBuf::from("/proj/content/new.md");
        let failing: DiscoveryHook = Arc::new(|_| anyhow::bail!("paths() failed"));
        let dist = tempfile::tempdir().unwrap();
        assert!(orch
            .tick_with_kinds(
                vec![
                    (stylesheet.clone(), ChangeKind::Modified),
                    (created.clone(), ChangeKind::Created),
                ],
                &noop_ctx(dist.path()),
                Some(&failing),
            )
            .is_err());
        assert_eq!(*orch.pipeline.applies.lock().unwrap(), 0);
        let deferred = orch.pipeline.deferred.lock().unwrap().clone();
        assert_eq!(deferred.len(), 1);
        assert!(deferred[0].0, "a stylesheet edit requests a CSS pass");
        assert!(deferred[0].1.upserted.contains(&stylesheet));

        let succeeding: DiscoveryHook = Arc::new(|_| Ok(DiscoveryOutcome::default()));
        orch.tick_with_kinds(
            vec![
                (stylesheet, ChangeKind::Modified),
                (created, ChangeKind::Created),
            ],
            &noop_ctx(dist.path()),
            Some(&succeeding),
        )
        .unwrap();
        assert_eq!(orch.pipeline.deferred.lock().unwrap().len(), 1);
        assert_eq!(*orch.pipeline.applies.lock().unwrap(), 1);
    }

    /// Records, per applied plan, whether a prepared refresh arrived with it.
    #[derive(Default)]
    struct PreparedRecordingPipeline {
        applies: Mutex<Vec<(RebuildPlan, bool)>>,
    }

    impl AssetPipeline for PreparedRecordingPipeline {
        fn apply(&self, plan: &RebuildPlan, ctx: &BuildContext) -> Result<BuildOutcome> {
            self.apply_prepared(plan, ctx, None)
        }

        fn apply_prepared(
            &self,
            plan: &RebuildPlan,
            _ctx: &BuildContext,
            prepared: Option<crate::PreparedRefresh>,
        ) -> Result<BuildOutcome> {
            self.applies
                .lock()
                .unwrap()
                .push((plan.clone(), prepared.is_some()));
            Ok(BuildOutcome::default())
        }
    }

    /// An orchestrator whose preparer counts its calls.
    fn preparing_orch() -> (
        BuildOrchestrator<PreparedRecordingPipeline>,
        Arc<std::sync::atomic::AtomicUsize>,
    ) {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_for_hook = Arc::clone(&calls);
        let preparer: crate::RendererPreparer = Arc::new(move |_plan| {
            calls_for_hook.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Some(crate::PreparedRefresh::new(|| {
                Ok(crate::RefreshOutcome::Skipped)
            }))
        });
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new(
                "/proj",
                vec![PathBuf::from("pages"), PathBuf::from("content")],
            )
            .with_renderer_preparer(preparer),
            make_graph(),
            PreparedRecordingPipeline::default(),
        );
        (orch, calls)
    }

    /// #4991 — a page edit prepares its refresh exactly once and hands it to
    /// the pipeline with the plan.
    #[test]
    fn an_edit_tick_prepares_its_refresh_and_hands_it_to_the_pipeline() {
        let (orch, calls) = preparing_orch();
        let dist = tempfile::tempdir().unwrap();
        orch.tick(vec!["/proj/pages/a.tsx"], &noop_ctx(dist.path()))
            .unwrap()
            .expect("a page edit applies");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        let applies = orch.pipeline.applies.lock().unwrap();
        assert_eq!(applies.len(), 1);
        assert!(!applies[0].0.pages.is_empty());
        assert!(applies[0].1, "the prepared refresh reaches the pipeline");
    }

    /// #5269 — every tick starts a new tick epoch before it prepares, so a
    /// result kept for one tick never reaches the next.
    #[test]
    fn each_tick_starts_a_new_epoch_before_it_prepares_5269() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_by_hook = Arc::clone(&seen);
        let preparer: crate::RendererPreparer = Arc::new(move |_plan| {
            seen_by_hook.lock().unwrap().push(tick_epoch());
            Some(crate::PreparedRefresh::new(|| {
                Ok(crate::RefreshOutcome::Skipped)
            }))
        });
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new(
                "/proj",
                vec![PathBuf::from("pages"), PathBuf::from("content")],
            )
            .with_renderer_preparer(preparer),
            make_graph(),
            PreparedRecordingPipeline::default(),
        );
        let dist = tempfile::tempdir().unwrap();
        let before = tick_epoch();
        orch.tick(vec!["/proj/pages/a.tsx"], &noop_ctx(dist.path()))
            .unwrap();
        orch.tick_with_kinds(
            vec![(
                PathBuf::from("/proj/pages/a.tsx"),
                zfb_watcher::ChangeKind::Modified,
            )],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2, "both ticks prepared");
        assert!(seen[0] > before, "the first tick's epoch is new");
        assert!(seen[1] > seen[0], "the second tick's epoch is newer");
    }

    /// #4991 — the kind-aware tick prepares too, and a tick with no
    /// renderer work (a stylesheet edit) prepares nothing.
    #[test]
    fn only_a_tick_that_reloads_the_renderer_prepares() {
        use zfb_watcher::ChangeKind;

        let (orch, calls) = preparing_orch();
        let dist = tempfile::tempdir().unwrap();
        orch.tick_with_kinds(
            vec![(
                PathBuf::from("/proj/styles/global.css"),
                ChangeKind::Modified,
            )],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap()
        .expect("a stylesheet edit applies");
        {
            let applies = orch.pipeline.applies.lock().unwrap();
            assert!(applies[0].0.pages.is_empty() && !applies[0].0.ssr_reload_needed);
            assert!(!applies[0].1);
        }
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);

        orch.tick_with_kinds(
            vec![(PathBuf::from("/proj/content/post.md"), ChangeKind::Modified)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap()
        .expect("a content edit applies");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(orch.pipeline.applies.lock().unwrap()[1].1);
    }

    /// #4991 invariant 5 — a tick the discovery hook already refreshed
    /// bundles once: a created file mixed with an edit takes the discovery
    /// refresh and prepares nothing for the edit.
    #[test]
    fn a_discovery_refreshed_tick_prepares_nothing() {
        use zfb_watcher::ChangeKind;

        let (orch, calls) = preparing_orch();
        let dist = tempfile::tempdir().unwrap();
        let discover: DiscoveryHook = Arc::new(|_| {
            Ok(DiscoveryOutcome {
                renderer_reloaded: true,
                ..DiscoveryOutcome::default()
            })
        });
        orch.tick_with_kinds(
            vec![
                (PathBuf::from("/proj/content/new.md"), ChangeKind::Created),
                (PathBuf::from("/proj/pages/a.tsx"), ChangeKind::Modified),
            ],
            &noop_ctx(dist.path()),
            Some(&discover),
        )
        .unwrap()
        .expect("the mixed tick applies");
        let applies = orch.pipeline.applies.lock().unwrap();
        assert_eq!(applies.len(), 1);
        assert!(applies[0].0.renderer_fresh);
        assert!(!applies[0].0.pages.is_empty(), "the edit is still rendered");
        assert!(!applies[0].1);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    /// #4992 — a refresh the discovery hook prepared reaches the pipeline
    /// as the tick's prepared refresh: the tick applies even with no page to
    /// render, reaches a reload site, bundles once, and is not narrowed.
    #[test]
    fn a_discovery_prepared_refresh_is_handed_to_the_pipeline() {
        use zfb_watcher::ChangeKind;

        let (orch, calls) = preparing_orch();
        let dist = tempfile::tempdir().unwrap();
        let discover: DiscoveryHook = Arc::new(|_| {
            Ok(DiscoveryOutcome {
                prepared: Some(crate::PreparedRefresh::new(|| {
                    Ok(crate::RefreshOutcome::Skipped)
                })),
                ..DiscoveryOutcome::default()
            })
        });
        orch.tick_with_kinds(
            vec![(PathBuf::from("/proj/content/new.md"), ChangeKind::Created)],
            &noop_ctx(dist.path()),
            Some(&discover),
        )
        .unwrap()
        .expect("a tick with a prepared discovery refresh applies");
        let applies = orch.pipeline.applies.lock().unwrap();
        assert_eq!(applies.len(), 1);
        let (plan, prepared) = &applies[0];
        assert!(*prepared, "the discovery refresh is the prepared refresh");
        assert!(!plan.renderer_fresh, "nothing was published before apply");
        assert!(
            plan_reloads_renderer(plan),
            "the plan reaches a reload site"
        );
        assert!(
            plan.content_narrowing
                .as_ref()
                .is_none_or(|narrowing| !narrowing.fan_out_safe),
            "a created file is never narrowed (G6)"
        );
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "one bundle per tick: the edit preparer does not run as well"
        );
    }

    #[test]
    fn plan_reloads_renderer_mirrors_the_pipelines_reload_sites() {
        let mut plan = RebuildPlan::empty();
        assert!(!plan_reloads_renderer(&plan), "no renderer work");
        plan.ssr_reload_needed = true;
        assert!(plan_reloads_renderer(&plan), "empty-selection SSR reload");
        plan.ssr_reload_needed = false;
        plan.pages = PageSelection::Specific([pid("/proj/pages/a.tsx")].into());
        assert!(plan_reloads_renderer(&plan), "reload ahead of the render");
        plan.renderer_fresh = true;
        assert!(!plan_reloads_renderer(&plan), "already refreshed");
    }

    fn make_orch<P: AssetPipeline>(pipeline: P) -> BuildOrchestrator<P> {
        BuildOrchestrator::new(
            OrchestratorConfig::new(
                "/proj",
                vec![PathBuf::from("pages"), PathBuf::from("content")],
            ),
            make_graph(),
            pipeline,
        )
    }

    #[test]
    fn declared_package_manifest_event_requests_css_even_though_json_is_data() {
        let manifest = PathBuf::from("/proj/node_modules/@fixture/widgets/wind.json");
        let ambient = PathBuf::from("/proj/node_modules/@fixture/widgets/other.json");
        let invalidation = crate::policy::RawImportInvalidation::default();
        invalidation
            .replace_css_manifests_read_since([manifest.clone()], std::time::SystemTime::now());
        let policy = GranularityPolicy::default().with_raw_import_invalidation(invalidation);
        let config = OrchestratorConfig::new(
            "/proj",
            vec![PathBuf::from("pages"), PathBuf::from("content")],
        )
        .with_policy(policy);
        let orch = BuildOrchestrator::new(config, make_graph(), CountingPipeline::default());
        assert!(orch.plan_for_changes([manifest.clone()]).rerun_css);
        assert!(!orch.plan_for_changes([ambient]).rerun_css);

        let applies = orch.pipeline.applies.clone();
        orch.tick_with_kinds(
            vec![(manifest, ChangeKind::Removed)],
            &noop_ctx(Path::new("/tmp")),
            None,
        )
        .unwrap();
        assert!(applies.lock().unwrap().last().unwrap().rerun_css);
    }

    #[test]
    fn css_config_events_request_css_without_graph_globals() {
        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new("/proj", vec![]),
            Arc::new(Mutex::new(DependencyGraph::new())),
            pipeline,
        );
        for path in ["/proj/zfb.config.json", "/proj/zfb.config.ts"] {
            assert!(!orch.graph.lock().unwrap().is_global(Path::new(path)));
            let plan = orch.plan_for_changes([path]);
            assert!(plan.rerun_css);
            assert!(!plan.rerun_islands);
            assert_css_change_paths(&plan, &[path], &[]);
            // With no pages, deletion would otherwise be a CSS no-op too.
            orch.tick_with_kinds(
                vec![(PathBuf::from(path), ChangeKind::Removed)],
                &noop_ctx(Path::new("/tmp")),
                None,
            )
            .unwrap();
            let recorded = applies.lock().unwrap();
            let removed = recorded.last().expect("config removal must reach pipeline");
            assert!(removed.rerun_css);
            assert!(!removed.rerun_islands);
            assert_css_change_paths(removed, &[], &[path]);
        }
        for path in [
            "/proj/data/config.json",
            "/proj/data/zfb.config.json",
            "/proj/node_modules/pkg/zfb.config.json",
        ] {
            assert!(!orch.plan_for_changes([path]).rerun_css, "{path}");
        }
    }

    #[tokio::test]
    async fn declared_package_manifest_watch_delivers_single_edit() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().canonicalize().unwrap();
        let manifest = project.join("node_modules/@fixture/widgets/wind.json");
        std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
        std::fs::write(&manifest, "v1").unwrap();
        let invalidation = crate::policy::RawImportInvalidation::default();
        invalidation
            .replace_css_manifests_read_since([manifest.clone()], std::time::SystemTime::now());
        let policy = GranularityPolicy::default().with_raw_import_invalidation(invalidation);
        let (mut watcher, mut rx) = Watcher::start_with_debounce(
            &project,
            std::iter::once("pages"),
            Duration::from_millis(50),
        )
        .unwrap();
        assert_eq!(
            register_dynamic_dependency_watches(&mut watcher, &project, &policy, &[]),
            vec![manifest.parent().unwrap().to_path_buf()]
        );
        settle_watch_with_sentinels(&mut rx, manifest.parent().unwrap(), "wind-manifest").await;
        std::fs::write(&manifest, "v2").unwrap();
        let observed = tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(change) = rx.recv().await {
                if change.path == manifest {
                    return Some(change.kind);
                }
            }
            None
        })
        .await
        .expect("declared package manifest edit must reach watcher");
        watcher.shutdown().await;
        assert!(matches!(
            observed,
            Some(ChangeKind::Created | ChangeKind::Modified)
        ));
    }

    // -----------------------------------------------------------------
    // Watch backend selection (issue #2174, constructor-selection site a)
    // -----------------------------------------------------------------

    #[test]
    fn watch_options_include_configs_and_mdx_map_even_when_absent() {
        let temp = tempfile::tempdir().unwrap();
        let config = OrchestratorConfig::new(temp.path(), vec![]);
        assert_eq!(
            watch_options_for(&config).exact_files,
            vec![
                temp.path().join("zfb.config.json"),
                temp.path().join("zfb.config.ts"),
                temp.path().join("mdx-components.tsx"),
            ]
        );
    }

    #[test]
    fn watch_options_for_defaults_to_native_backend() {
        let config = OrchestratorConfig::new("/proj", vec![PathBuf::from("pages")]);
        let options = watch_options_for(&config);
        assert_eq!(options.backend, WatchBackend::Native);
    }

    #[test]
    fn watch_options_for_selects_poll_backend_when_configured() {
        let poll_backend = WatchBackend::Poll {
            interval: Duration::from_millis(250),
        };
        let config = OrchestratorConfig::new("/proj", vec![PathBuf::from("pages")])
            .with_backend(poll_backend);
        let options = watch_options_for(&config);
        assert_eq!(options.backend, poll_backend);
    }

    #[test]
    fn watch_options_for_carries_the_configured_debounce_alongside_the_backend() {
        let poll_backend = WatchBackend::Poll {
            interval: Duration::from_millis(250),
        };
        let config = OrchestratorConfig::new("/proj", vec![PathBuf::from("pages")])
            .with_debounce(Duration::from_millis(10))
            .with_backend(poll_backend);
        let options = watch_options_for(&config);
        assert_eq!(options.debounce, Duration::from_millis(10));
        assert_eq!(options.backend, poll_backend);
    }

    #[test]
    fn page_change_dirties_only_that_page() {
        let orch = make_orch(CountingPipeline::default());
        let plan = orch.plan_for_changes(vec![PathBuf::from("/proj/pages/a.tsx")]);
        match plan.pages {
            PageSelection::Specific(s) => {
                assert!(s.contains(&pid("/proj/pages/a.tsx")));
                assert!(!s.contains(&pid("/proj/pages/b.tsx")));
            }
            other => unreachable!("expected PageSelection::Specific, got {other:?}"),
        }
        assert!(!plan.rerun_css);
        assert!(
            plan.rerun_islands,
            "editing a scanned page can change concrete boundary targets"
        );
    }

    #[test]
    fn shared_component_dirties_all_consumers() {
        let orch = make_orch(CountingPipeline::default());
        let plan = orch.plan_for_changes(vec![PathBuf::from("/proj/components/Header.tsx")]);
        match plan.pages {
            PageSelection::Specific(s) => {
                assert!(s.contains(&pid("/proj/pages/a.tsx")));
                assert!(s.contains(&pid("/proj/pages/b.tsx")));
                assert!(!s.contains(&pid("/proj/pages/c.tsx")));
            }
            other => unreachable!("expected PageSelection::Specific, got {other:?}"),
        }
        // components/ is in default islands roots -> islands rerun.
        assert!(plan.rerun_islands);
        // #1288 — a component (`Module`) edit now also re-runs the CSS content
        // scan, because it may author a new utility class that must be
        // emitted into `/assets/styles.css` without touching the CSS entry
        // (symptom C of #1284). This flipped from the previous `!rerun_css`.
        assert!(plan.rerun_css);
    }

    /// Issue #1804 (Tailwind Sibling Source epic #1799, Wave 3 confirm
    /// pass): end-to-end proof of the invalidation chain a workspace-sibling
    /// mirror root relies on, with NO `external_invalidation` hook
    /// configured — the realistic zfb dev-server default (`grep -rn
    /// with_external_invalidation crates/zfb/src` finds no call site; only
    /// `zfb-build`'s own tests and the opt-in consumer API exercise the
    /// hook). The chain:
    ///
    /// 1. An out-of-root `.tsx` classifies as `PathClass::Module` via
    ///    extension sniff, NOT the in-tree root-segment walk — proven
    ///    directly by `out_of_root_paths_skip_root_segment_walk` in
    ///    `policy.rs` (`classify_change_with_content_roots`,
    ///    `policy.rs:349-358` region).
    /// 2. That `Module` classification hits the SAME unconditional #1288
    ///    `mark_css` rule `shared_component_dirties_all_consumers` (just
    ///    above) proves for an IN-root path — the main classified-path arm
    ///    does not distinguish in-root from out-of-root, only `PathClass`.
    /// 3. `plan.rerun_css` being set is what
    ///    `pipeline::dev::tests::css_rerun_invokes_callback` proves drives
    ///    `ctx.run_css()` (`pipeline/dev.rs`, the `if plan.rerun_css { .. }`
    ///    block).
    ///
    /// **Scope boundary:** this chain proves the `.tsx` /
    /// `PathClass::Module` sibling-edit path. `.md`/`.mdx` siblings
    /// classify as `PathClass::Content` instead and use the separate
    /// `content_under_css_mirror_root` gate added for issue #1819: those
    /// edits rerun the scan only when they are under a registered CSS
    /// mirror root. Ordinary in-project content edits remain cheap and do
    /// not rerun the scan.
    #[test]
    fn out_of_root_module_change_without_hook_still_reruns_css() {
        let orch = make_orch(CountingPipeline::default());
        let plan = orch.plan_for_changes(vec![PathBuf::from("/srv/shared/lib/Utils.tsx")]);
        assert!(
            plan.pages.is_all(),
            "the graph has no edges for an unknown out-of-root module, so the \
             conservative PageSelection::All fallback applies here -- accepted \
             in this epic (narrowing aggregate-page provenance is issue #1583's \
             job, NOT this one); got {:?}",
            plan.pages,
        );
        assert!(
            plan.rerun_css,
            "an out-of-root Module change must still rerun the CSS content scan (#1288)"
        );
    }

    fn page_set(pages: &[&str]) -> PageSelection {
        PageSelection::Specific(pages.iter().map(|p| pid(p)).collect())
    }

    /// The plan fold's page selection across every arm that can select
    /// pages or force `All`.
    #[test]
    fn fold_selects_pages_per_arm() {
        // Known content path: its graph consumers.
        let plan = make_orch(CountingPipeline::default())
            .plan_for_changes(vec![PathBuf::from("/proj/content/post.md")]);
        assert_eq!(plan.pages, page_set(&["/proj/pages/c.tsx"]));

        // Unknown content path: the conservative All fallback.
        let plan = make_orch(CountingPipeline::default())
            .plan_for_changes(vec![PathBuf::from("/proj/content/new.md")]);
        assert!(plan.pages.is_all());

        // Global early return: the trailing path is swallowed into triggers.
        let plan = make_orch(CountingPipeline::default()).plan_for_changes(vec![
            PathBuf::from("/proj/zfb.config.ts"),
            PathBuf::from("/proj/content/post.md"),
        ]);
        assert!(plan.pages.is_all());
        assert_eq!(plan.triggers.len(), 2);

        // External override: the hook verdict, not the External All arm.
        let hook: ExternalInvalidationHook = Arc::new(|_| Some(vec![pid("/proj/pages/b.tsx")]));
        let plan = make_orch_with_external_hook(CountingPipeline::default(), hook)
            .plan_for_changes(vec![PathBuf::from("/ext/skills/foo.mdx")]);
        assert_eq!(plan.pages, page_set(&["/proj/pages/b.tsx"]));

        // Plugin-watch invalidation forces All whatever the path classifies as.
        let watched = PathBuf::from("/proj/data/watched.json");
        let plan = BuildOrchestrator::new(
            OrchestratorConfig::new(
                "/proj",
                vec![PathBuf::from("pages"), PathBuf::from("content")],
            )
            .with_policy(policy_with_plugin_watch_files([watched.clone()])),
            make_graph(),
            CountingPipeline::default(),
        )
        .plan_for_changes(vec![watched]);
        assert!(plan.pages.is_all());

        // SSR module dependency (#3162): the additive Module-edge selection.
        let dep = PathBuf::from("/proj/packages/data/value.json");
        let invalidation = crate::policy::RawImportInvalidation::default();
        invalidation.replace_ssr_module_deps([dep.clone()]);
        let mut g = DependencyGraph::new();
        g.upsert(PageDeps::new(
            pid("/proj/pages/a.tsx"),
            vec![(dep.clone(), DepKind::Module)],
        ));
        let plan = BuildOrchestrator::new(
            OrchestratorConfig::new(
                "/proj",
                vec![PathBuf::from("pages"), PathBuf::from("content")],
            )
            .with_policy(GranularityPolicy::default().with_raw_import_invalidation(invalidation)),
            Arc::new(Mutex::new(g)),
            CountingPipeline::default(),
        )
        .plan_for_changes(vec![dep]);
        assert!(plan.ssr_reload_needed);
        assert!(matches!(
            &plan.pages,
            PageSelection::Specific(set) if set.contains(&pid("/proj/pages/a.tsx"))
        ));
    }

    /// A Removed and a re-reported path in one tick: after `remove_node`
    /// the re-reported path is unknown to the graph, so the tick selects
    /// every page.
    #[test]
    fn removed_then_recreated_content_in_one_tick_selects_all() {
        let post = PathBuf::from("/proj/content/post.md");
        let dist = tempfile::tempdir().unwrap();
        let orch = make_orch(CountingPipeline::default());
        let applies = orch.pipeline.applies.clone();
        orch.tick_with_kinds(
            vec![
                (post.clone(), ChangeKind::Removed),
                (post, ChangeKind::Created),
            ],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();
        let applied = applies.lock().unwrap();
        assert_eq!(applied.len(), 1);
        // `All`, resolved against the graph before apply.
        assert_eq!(
            applied[0].pages,
            page_set(&[
                "/proj/pages/a.tsx",
                "/proj/pages/b.tsx",
                "/proj/pages/c.tsx"
            ])
        );
    }

    /// A removed Global file selects every page, reruns CSS and islands and
    /// reloads the SSR host.
    #[test]
    fn removed_global_file_selects_every_page() {
        let dist = tempfile::tempdir().unwrap();
        let orch = make_orch(CountingPipeline::default());
        let applies = orch.pipeline.applies.clone();
        orch.tick_with_kinds(
            vec![(PathBuf::from("/proj/zfb.config.ts"), ChangeKind::Removed)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();
        let applied = applies.lock().unwrap();
        assert_eq!(applied.len(), 1);
        assert_eq!(
            applied[0].pages,
            page_set(&[
                "/proj/pages/a.tsx",
                "/proj/pages/b.tsx",
                "/proj/pages/c.tsx"
            ])
        );
        assert!(applied[0].rerun_css && applied[0].rerun_islands && applied[0].ssr_reload_needed);
    }

    /// Issues #2063 / #2064 — what the dev server's content-provenance
    /// FAILURE path actually costs.
    ///
    /// When `reconcile_content_provenance` errors, the dev session wipes
    /// every `DepKind::Content` edge from this graph (see
    /// `replace_content_edges` in `crates/zfb/src/commands/dev.rs`). This
    /// test models exactly that end state — page `c` keeps its self-edge but
    /// no longer records `content/post.md` — and pins the consequence: the
    /// content path becomes UNKNOWN to the graph, which trips the
    /// conservative `PageSelection::All` fallback.
    ///
    /// That is the load-bearing fact for #2063's hypothesis. A provenance
    /// failure degrades to "rebuild EVERY page" for edits, never to "rebuild
    /// NO page", so it cannot be what empties `BuildOutcome::pages_stale`
    /// on an edit and gates `ReloadEvent::Page` out of `outcome_to_events`.
    /// The removed-path fold needs its own pre-removal fallback (issue #3823).
    #[test]
    fn content_edit_after_a_provenance_wipe_falls_back_to_a_full_rebuild() {
        let mut g = DependencyGraph::new();
        // The post-wipe shape: the page survives, its Content edge does not.
        g.upsert(PageDeps::new(pid("/proj/pages/c.tsx"), vec![]));
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new(
                "/proj",
                vec![PathBuf::from("pages"), PathBuf::from("content")],
            ),
            Arc::new(Mutex::new(g)),
            CountingPipeline::default(),
        );

        let plan = orch.plan_for_changes(vec![PathBuf::from("/proj/content/post.md")]);
        assert!(
            plan.pages.is_all(),
            "a content path the graph no longer knows must take the conservative \
             whole-site fallback — narrowing off, NOT rendering off; got {:?}",
            plan.pages,
        );
    }

    /// Issue #3823: a request can clear Content provenance before the
    /// watcher delivers Removed. The removal tick must still stale every
    /// surviving page so an already-rendered collection index is refreshed.
    #[test]
    fn removed_content_with_unavailable_provenance_rebuilds_surviving_pages() {
        for empty_reverse_entry in [false, true] {
            let deleted = PathBuf::from("/proj/content/post.md");
            let mut graph = DependencyGraph::new();
            let index = pid("/proj/pages/index.tsx");
            graph.upsert(PageDeps::new(
                index.clone(),
                vec![(deleted.clone(), DepKind::Content)],
            ));
            graph.upsert(PageDeps::new(pid("/proj/pages/other.tsx"), vec![]));
            // Model the failed request's edge wipe before the Removed event.
            graph.upsert(PageDeps::new(index, vec![]));
            if empty_reverse_entry {
                graph.add_node(deleted.clone());
                assert!(graph.consumers_of(&deleted).unwrap().is_empty());
            }
            assert!(!graph.knows(&deleted));
            let pipeline = CountingPipeline::default();
            let applies = pipeline.applies.clone();
            let orch = BuildOrchestrator::new(
                OrchestratorConfig::new(
                    "/proj",
                    vec![PathBuf::from("pages"), PathBuf::from("content")],
                ),
                Arc::new(Mutex::new(graph)),
                pipeline,
            );
            let dist = tempfile::tempdir().unwrap();
            orch.tick_with_kinds(
                vec![(deleted, ChangeKind::Removed)],
                &noop_ctx(dist.path()),
                None,
            )
            .unwrap();
            let plans = applies.lock().unwrap();
            assert_eq!(plans.len(), 1);
            assert_eq!(
                plans[0].pages,
                PageSelection::Specific(
                    [pid("/proj/pages/index.tsx"), pid("/proj/pages/other.tsx")].into()
                ),
                "unknown content removal must resolve All before apply (empty reverse entry: {empty_reverse_entry})"
            );
        }
    }

    #[test]
    fn removed_content_with_known_consumers_stays_precise() {
        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let orch = make_orch(pipeline);
        let dist = tempfile::tempdir().unwrap();
        orch.tick_with_kinds(
            vec![(PathBuf::from("/proj/content/post.md"), ChangeKind::Removed)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();
        let plans = applies.lock().unwrap();
        assert_eq!(plans.len(), 1);
        assert_eq!(
            plans[0].pages,
            PageSelection::Specific([pid("/proj/pages/c.tsx")].into()),
        );
    }

    #[test]
    fn removed_page_and_its_known_content_stay_precise_in_either_order() {
        let page = PathBuf::from("/proj/pages/detail.tsx");
        let content = PathBuf::from("/proj/content/post.md");
        let unrelated = pid("/proj/pages/unrelated.tsx");
        for page_first in [false, true] {
            let mut graph = DependencyGraph::new();
            graph.upsert(PageDeps::new(
                PageId::new(page.clone()),
                vec![(content.clone(), DepKind::Content)],
            ));
            graph.upsert(PageDeps::new(unrelated.clone(), vec![]));
            let pipeline = CountingPipeline::default();
            let applies = pipeline.applies.clone();
            let orch = BuildOrchestrator::new(
                OrchestratorConfig::new(
                    "/proj",
                    vec![PathBuf::from("pages"), PathBuf::from("content")],
                ),
                Arc::new(Mutex::new(graph)),
                pipeline,
            );
            let removals = if page_first {
                vec![page.clone(), content.clone()]
            } else {
                vec![content.clone(), page.clone()]
            };
            let dist = tempfile::tempdir().unwrap();
            orch.tick_with_kinds(
                removals
                    .into_iter()
                    .map(|path| (path, ChangeKind::Removed))
                    .collect(),
                &noop_ctx(dist.path()),
                None,
            )
            .unwrap();
            let plans = applies.lock().unwrap();
            assert_eq!(plans.len(), 1);
            assert_eq!(
                plans[0].pages,
                PageSelection::Specific([PageId::new(page.clone())].into()),
                "batch order must not select unrelated pages (page first: {page_first})"
            );
            assert!(
                plans[0].rerun_islands,
                "page removal must retain its boundary refresh"
            );
            assert!(
                plans[0].ssr_reload_needed,
                "removals must refresh the renderer"
            );
        }
    }

    #[test]
    fn removed_non_content_with_unknown_provenance_does_not_fan_out() {
        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let orch = make_orch(pipeline);
        let dist = tempfile::tempdir().unwrap();
        orch.tick_with_kinds(
            vec![(
                PathBuf::from("/proj/data/missing.json"),
                ChangeKind::Removed,
            )],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();
        let plans = applies.lock().unwrap();
        assert_eq!(plans.len(), 1);
        assert!(plans[0].pages.is_empty());
    }

    #[test]
    fn css_change_triggers_css_pipeline_only() {
        let orch = make_orch(CountingPipeline::default());
        let plan = orch.plan_for_changes(vec![PathBuf::from("/proj/styles/main.css")]);
        assert!(plan.rerun_css);
        assert!(!plan.rerun_islands);
        // No pages depend on this CSS file directly.
        assert!(plan.pages.is_empty());
    }

    #[test]
    fn global_change_promotes_to_full_rebuild() {
        let orch = make_orch(CountingPipeline::default());
        let plan = orch.plan_for_changes(vec![PathBuf::from("/proj/zfb.config.ts")]);
        assert!(plan.pages.is_all());
        assert!(plan.rerun_css);
        assert!(plan.rerun_islands);
    }

    /// Round 2 regression guard: when a Global change fires, each
    /// trigger path must appear exactly once in `plan.triggers`. The
    /// previous code recorded the change once via `record_trigger` and
    /// then re-pushed the same path into `full.triggers`, doubling it.
    #[test]
    fn global_change_does_not_duplicate_trigger_paths() {
        let orch = make_orch(CountingPipeline::default());
        let cfg = PathBuf::from("/proj/zfb.config.ts");
        let other = PathBuf::from("/proj/pages/a.tsx");
        let plan = orch.plan_for_changes(vec![cfg.clone(), other.clone()]);
        assert_eq!(plan.triggers, vec![cfg, other]);
    }

    #[test]
    fn content_change_dirties_consumer_pages() {
        let orch = make_orch(CountingPipeline::default());
        let plan = orch.plan_for_changes(vec![PathBuf::from("/proj/content/post.md")]);
        match plan.pages {
            PageSelection::Specific(s) => {
                assert_eq!(s, BTreeSet::from([pid("/proj/pages/c.tsx")]));
            }
            other => unreachable!("expected PageSelection::Specific, got {other:?}"),
        }
    }

    #[test]
    fn unclassified_change_with_no_consumers_is_noop() {
        let orch = make_orch(CountingPipeline::default());
        let plan = orch.plan_for_changes(vec![PathBuf::from("/proj/some-random-thing")]);
        assert!(plan.is_noop());
    }

    /// Deep-review regression (PR #376): a file change OUTSIDE the
    /// project root with a non-whitelisted extension (e.g. `logo.png`,
    /// `schema.graphql`) used to silently no-op because the
    /// `Unclassified` branch in `plan_for_changes` doesn't fall back to
    /// `PageSelection::All`. The `External` variant added in the same
    /// fix triggers a conservative full rebuild so the
    /// `extraWatchPaths` feature actually fires when the watcher does.
    #[test]
    fn external_change_with_non_whitelisted_extension_triggers_full_rebuild() {
        let orch = make_orch(CountingPipeline::default());
        let plan = orch.plan_for_changes(vec![PathBuf::from("/srv/shared/assets/logo.png")]);
        assert!(
            plan.pages.is_all(),
            "external file with non-whitelisted extension must trigger PageSelection::All; got {:?}",
            plan.pages,
        );
        // The orchestrator's policy doesn't decide CSS/islands re-runs
        // for External — only pages. CSS / islands stay false unless
        // the user's other changes set them.
    }

    /// Sister regression: a file with NO extension at all under an
    /// extra watch root (e.g. `Makefile`, `Dockerfile`) also re-routes
    /// through `External` and triggers a full rebuild.
    #[test]
    fn external_change_with_no_extension_triggers_full_rebuild() {
        let orch = make_orch(CountingPipeline::default());
        let plan = orch.plan_for_changes(vec![PathBuf::from("/srv/shared/Makefile")]);
        assert!(plan.pages.is_all());
    }

    // ── Opt-in external-change narrowing hook (issue #1038) ─────────────

    /// Build an orchestrator whose config carries the given
    /// `external_invalidation` hook.
    fn make_orch_with_external_hook<P: AssetPipeline>(
        pipeline: P,
        hook: ExternalInvalidationHook,
    ) -> BuildOrchestrator<P> {
        BuildOrchestrator::new(
            OrchestratorConfig::new(
                "/proj",
                vec![PathBuf::from("pages"), PathBuf::from("content")],
            )
            .with_external_invalidation(hook),
            make_graph(),
            pipeline,
        )
    }

    /// When the hook maps an external path to a specific page set, the
    /// plan narrows to exactly that subset instead of the conservative
    /// `PageSelection::All`. The SSR host reload still fires.
    #[test]
    fn external_hook_some_narrows_to_specific_pages() {
        let hook: ExternalInvalidationHook =
            Arc::new(|_path: &Path| Some(vec![pid("/proj/pages/a.tsx")]));
        let orch = make_orch_with_external_hook(CountingPipeline::default(), hook);
        let plan = orch.plan_for_changes(vec![PathBuf::from("/srv/shared/assets/logo.png")]);
        match &plan.pages {
            PageSelection::Specific(s) => {
                assert_eq!(*s, BTreeSet::from([pid("/proj/pages/a.tsx")]));
            }
            other => unreachable!("expected PageSelection::Specific, got {other:?}"),
        }
        // Narrowing must NOT suppress the SSR reload — only the page set
        // is narrowed, the host reload always fires for an external change.
        assert!(plan.ssr_reload_needed);
    }

    /// An empty `Some(vec![])` verdict narrows to "no pages" — the
    /// consumer asserts this external change is not page-renderable. The
    /// SSR reload still fires (it is never gated by the hook).
    #[test]
    fn external_hook_some_empty_narrows_to_no_pages() {
        let hook: ExternalInvalidationHook = Arc::new(|_path: &Path| Some(vec![]));
        let orch = make_orch_with_external_hook(CountingPipeline::default(), hook);
        let plan = orch.plan_for_changes(vec![PathBuf::from("/srv/shared/assets/logo.png")]);
        assert!(plan.pages.is_empty());
        assert!(!plan.pages.is_all());
        assert!(plan.ssr_reload_needed);
    }

    /// When the hook returns `None` (cannot map this path), the plan
    /// falls back to the conservative `PageSelection::All` default.
    #[test]
    fn external_hook_none_falls_back_to_full_rebuild() {
        let hook: ExternalInvalidationHook = Arc::new(|_path: &Path| None);
        let orch = make_orch_with_external_hook(CountingPipeline::default(), hook);
        let plan = orch.plan_for_changes(vec![PathBuf::from("/srv/shared/assets/logo.png")]);
        assert!(
            plan.pages.is_all(),
            "a None hook verdict must keep the conservative All default; got {:?}",
            plan.pages,
        );
        assert!(plan.ssr_reload_needed);
    }

    /// Codex-review finding (issue #1038): an out-of-root file with a
    /// WHITELISTED extension (e.g. a skill `foo.mdx`) classifies as
    /// `Content`, never reaching the `External` arm — yet it is the
    /// issue's primary `foo.mdx → /skills/foo` use case. The hook keys on
    /// out-of-root, not on `PathClass::External`, so it must narrow this
    /// too rather than falling back to the `Content`-arm `All`.
    #[test]
    fn external_hook_narrows_out_of_root_whitelisted_extension() {
        let hook: ExternalInvalidationHook =
            Arc::new(|_path: &Path| Some(vec![pid("/proj/pages/a.tsx")]));
        let orch = make_orch_with_external_hook(CountingPipeline::default(), hook);
        // `.mdx` is whitelisted → would classify as Content, not External.
        let plan = orch.plan_for_changes(vec![PathBuf::from("/srv/skills/foo.mdx")]);
        match &plan.pages {
            PageSelection::Specific(s) => {
                assert_eq!(*s, BTreeSet::from([pid("/proj/pages/a.tsx")]));
            }
            other => unreachable!("expected PageSelection::Specific, got {other:?}"),
        }
        assert!(plan.ssr_reload_needed);
    }

    /// Default (no hook) for an out-of-root whitelisted-extension file
    /// stays conservative: the graph has no edges for it, so the `Content`
    /// arm's empty-dirty fallback yields `PageSelection::All`. Guards that
    /// the new pre-pass does not change the no-hook contract.
    #[test]
    fn out_of_root_whitelisted_extension_without_hook_is_full_rebuild() {
        let orch = make_orch(CountingPipeline::default());
        let plan = orch.plan_for_changes(vec![PathBuf::from("/srv/skills/foo.mdx")]);
        assert!(plan.pages.is_all());
    }

    /// Codex-review regression (issue #1038): narrowing the page set for an
    /// out-of-root CSS file must NOT suppress the CSS rerun. The hook's
    /// verdict narrows only the page selection; the `rerun_css` asset flag
    /// that the `Style` class arm would have set must still fire, or the
    /// consumer ends up with a stale stylesheet in `dist/assets/`.
    #[test]
    fn external_hook_narrowing_css_still_reruns_css() {
        let hook: ExternalInvalidationHook =
            Arc::new(|_path: &Path| Some(vec![pid("/proj/pages/a.tsx")]));
        let orch = make_orch_with_external_hook(CountingPipeline::default(), hook);
        let plan = orch.plan_for_changes(vec![PathBuf::from("/srv/shared/styles/theme.css")]);
        match &plan.pages {
            PageSelection::Specific(s) => {
                assert_eq!(*s, BTreeSet::from([pid("/proj/pages/a.tsx")]));
            }
            other => unreachable!("expected PageSelection::Specific, got {other:?}"),
        }
        assert!(
            plan.rerun_css,
            "narrowing an external CSS path must still rerun the CSS pipeline"
        );
        assert!(plan.ssr_reload_needed);
    }

    /// Codex-review regression (issue #1038): narrowing the page set for an
    /// out-of-root islands module must NOT suppress the islands re-bundle.
    /// The `.tsx` under a `components` segment classifies as a `Module` and
    /// is an islands candidate, so the `rerun_islands` flag the Module arm
    /// would have set must still fire alongside the narrowed page set.
    #[test]
    fn external_hook_narrowing_islands_module_still_reruns_islands() {
        let hook: ExternalInvalidationHook =
            Arc::new(|_path: &Path| Some(vec![pid("/proj/pages/a.tsx")]));
        let orch = make_orch_with_external_hook(CountingPipeline::default(), hook);
        let plan = orch.plan_for_changes(vec![PathBuf::from("/srv/shared/components/Widget.tsx")]);
        match &plan.pages {
            PageSelection::Specific(s) => {
                assert_eq!(*s, BTreeSet::from([pid("/proj/pages/a.tsx")]));
            }
            other => unreachable!("expected PageSelection::Specific, got {other:?}"),
        }
        assert!(
            plan.rerun_islands,
            "narrowing an external islands module must still rerun the islands bundle"
        );
        assert!(plan.ssr_reload_needed);
    }

    /// Issue #1804 (Tailwind Sibling Source epic #1799, Wave 3 confirm
    /// pass): the #1288 rule — a `Module` change may author a new zudo-wind
    /// utility class, so `mark_css` fires unconditionally on any
    /// `Module`-classified change — was applied only in the main
    /// classified-path arm, never in this external-override arm. A
    /// narrowing hook could accept an out-of-root `.tsx` edit and the CSS
    /// content scan would never re-run, leaving a newly-introduced utility
    /// class unemitted from `dist/assets/styles-*.css`.
    ///
    /// `lib/` is deliberately NOT one of the default `islands_roots`
    /// (`components`, `src`), so `rerun_islands` stays false here — this
    /// isolates the CSS-only assertion from the islands rule the sibling
    /// test above already covers.
    #[test]
    fn external_hook_narrowing_module_still_reruns_css() {
        let hook: ExternalInvalidationHook =
            Arc::new(|_path: &Path| Some(vec![pid("/proj/pages/a.tsx")]));
        let orch = make_orch_with_external_hook(CountingPipeline::default(), hook);
        let plan = orch.plan_for_changes(vec![PathBuf::from("/srv/shared/lib/Utils.tsx")]);
        match &plan.pages {
            PageSelection::Specific(s) => {
                assert_eq!(*s, BTreeSet::from([pid("/proj/pages/a.tsx")]));
            }
            other => unreachable!("expected PageSelection::Specific, got {other:?}"),
        }
        assert!(
            plan.rerun_css,
            "narrowing an external Module path must still rerun the CSS content scan (#1288)"
        );
        assert!(
            !plan.rerun_islands,
            "lib/ is not an islands root by default; only the CSS rule should fire here"
        );
        assert!(plan.ssr_reload_needed);
    }

    /// The hook receives the actual changed path so it can map it. Two
    /// different external paths can narrow to different page subsets.
    #[test]
    fn external_hook_receives_changed_path() {
        let hook: ExternalInvalidationHook = Arc::new(|path: &Path| {
            if path.ends_with("a.skill") {
                Some(vec![pid("/proj/pages/a.tsx")])
            } else {
                Some(vec![pid("/proj/pages/b.tsx")])
            }
        });
        let orch = make_orch_with_external_hook(CountingPipeline::default(), hook);

        let plan_a = orch.plan_for_changes(vec![PathBuf::from("/srv/skills/a.skill")]);
        match &plan_a.pages {
            PageSelection::Specific(s) => {
                assert_eq!(*s, BTreeSet::from([pid("/proj/pages/a.tsx")]));
            }
            other => unreachable!("expected Specific, got {other:?}"),
        }

        let plan_b = orch.plan_for_changes(vec![PathBuf::from("/srv/skills/b.skill")]);
        match &plan_b.pages {
            PageSelection::Specific(s) => {
                assert_eq!(*s, BTreeSet::from([pid("/proj/pages/b.tsx")]));
            }
            other => unreachable!("expected Specific, got {other:?}"),
        }
    }

    // ── Content-narrowing hint production (issue #958, §3) ──────────────

    /// Build a no-op `BuildContext` for driving `tick_with_kinds` against
    /// the recording [`CountingPipeline`].
    fn noop_ctx(dist: &std::path::Path) -> BuildContext {
        BuildContext {
            dist_root: dist.to_path_buf(),
            render_pages: Arc::new(|_, _| Ok(vec![])),
            run_css: None,
            run_islands: None,
            run_client_scripts: None,
            reload_renderer: None,
        }
    }

    /// Record the applied plan, checking the pre-existing scheduling decisions
    /// before each CSS change-set regression assertion below.
    fn css_change_tick(
        changes: &[(&str, ChangeKind)],
        known: &[&str],
        pages: &[&str],
        rerun_css: bool,
    ) -> RebuildPlan {
        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let (orch, registry) = make_orch_with_known_content(pipeline, known);
        for path in known {
            assert!(registry.contains(std::path::Path::new(path)));
        }
        let dist = tempfile::tempdir().unwrap();
        assert!(orch
            .tick_with_kinds(
                changes
                    .iter()
                    .map(|(path, kind)| (PathBuf::from(path), *kind))
                    .collect(),
                &noop_ctx(dist.path()),
                None,
            )
            .unwrap()
            .is_some());
        let plans = applies.lock().unwrap();
        assert_eq!(plans.len(), 1, "the CSS hints must reach an applied plan");
        let plan = plans[0].clone();
        assert_eq!(plan.rerun_css, rerun_css);
        assert_eq!(
            plan.pages,
            PageSelection::Specific(pages.iter().map(|path| pid(path)).collect())
        );
        plan
    }

    fn assert_css_change_paths(plan: &RebuildPlan, upserted: &[&str], removed: &[&str]) {
        assert_eq!(
            plan.css_changes,
            crate::plan::CssChangeSet {
                upserted: upserted.iter().map(PathBuf::from).collect(),
                removed: removed.iter().map(PathBuf::from).collect(),
            },
            "applied CSS change set must preserve every delivered path and kind"
        );
    }

    const CSS_CHANGE_ALL_PAGES: &[&str] = &[
        "/proj/pages/a.tsx",
        "/proj/pages/b.tsx",
        "/proj/pages/c.tsx",
    ];

    /// Issue #5113: only the vanished temp half of an atomic save is
    /// dropped; an unrelated vanished file, a plugin-watched one and a
    /// directory keep their change.
    #[test]
    fn atomic_save_temp_paths_are_dropped_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let posts = root.join("content/posts");
        std::fs::create_dir_all(&posts).unwrap();
        let entry = posts.join("a.md");
        std::fs::write(&entry, "---\ntitle: A\n---\n").unwrap();
        let temp = posts.join("a.md.tmp~");
        let sed = posts.join("sedAb12Cd");
        let swap = posts.join(".a.md.swp");
        let unrelated = posts.join("notes.txt");
        let watched = posts.join("a.md.watched");
        let gone_dir = posts.join("a.md-drafts");
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new(root.clone(), vec![PathBuf::from("pages")])
                .with_policy(policy_with_plugin_watch_files([watched.clone()])),
            make_graph(),
            CountingPipeline::default(),
        );
        let kept = orch.drop_atomic_save_temp_paths(vec![
            (temp, ChangeKind::Removed),
            (sed, ChangeKind::Removed),
            (swap, ChangeKind::Created),
            (unrelated.clone(), ChangeKind::Removed),
            (watched.clone(), ChangeKind::Removed),
            (entry.clone(), ChangeKind::Modified),
        ]);
        assert_eq!(
            kept,
            vec![
                (unrelated, ChangeKind::Removed),
                (watched, ChangeKind::Removed),
                (entry.clone(), ChangeKind::Modified),
            ]
        );
        // Without a saved sibling in the same tick nothing is dropped.
        let lone = vec![(posts.join("a.md.tmp~"), ChangeKind::Removed)];
        assert_eq!(orch.drop_atomic_save_temp_paths(lone.clone()), lone);
        // `a.md-drafts` derives from `a.md` by name but holds a known page.
        orch.config
            .policy
            .known_pages
            .replace([gone_dir.join("x.tsx")]);
        let with_dir = vec![
            (gone_dir, ChangeKind::Removed),
            (entry, ChangeKind::Modified),
        ];
        assert_eq!(orch.drop_atomic_save_temp_paths(with_dir.clone()), with_dir);
    }

    /// Issue #5142: macOS BSD `sed -i` leaves `.!<pid>!<filename>`, which
    /// keeps the target's source extension. That temp is dropped with the
    /// edit; a different embedded name, a non-digit pid, a temp that still
    /// exists, and a tracked path are not.
    #[test]
    fn bsd_sed_inplace_temp_is_dropped_even_with_a_source_extension() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let posts = root.join("content/posts");
        std::fs::create_dir_all(&posts).unwrap();
        let entry = posts.join("a.md");
        std::fs::write(&entry, "---\ntitle: A\n---\n").unwrap();
        let bsd = posts.join(".!57540!a.md");
        let other = posts.join(".!57540!b.md");
        let not_pid = posts.join(".!abcd!a.md");
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new(root.clone(), vec![PathBuf::from("pages")]),
            make_graph(),
            CountingPipeline::default(),
        );
        let kept = orch.drop_atomic_save_temp_paths(vec![
            (bsd.clone(), ChangeKind::Removed),
            (other.clone(), ChangeKind::Removed),
            (not_pid.clone(), ChangeKind::Removed),
            (entry.clone(), ChangeKind::Modified),
        ]);
        assert_eq!(
            kept,
            vec![
                (other.clone(), ChangeKind::Removed),
                (not_pid.clone(), ChangeKind::Removed),
                (entry.clone(), ChangeKind::Modified),
            ]
        );
        let lone = vec![(bsd.clone(), ChangeKind::Removed)];
        assert_eq!(orch.drop_atomic_save_temp_paths(lone.clone()), lone);

        std::fs::write(&bsd, "still here").unwrap();
        let present = vec![
            (bsd.clone(), ChangeKind::Removed),
            (entry.clone(), ChangeKind::Modified),
        ];
        assert_eq!(orch.drop_atomic_save_temp_paths(present.clone()), present);
        std::fs::remove_file(&bsd).unwrap();

        orch.config.policy.known_pages.replace([bsd.clone()]);
        let tracked = vec![
            (bsd.clone(), ChangeKind::Removed),
            (entry.clone(), ChangeKind::Modified),
        ];
        assert_eq!(orch.drop_atomic_save_temp_paths(tracked.clone()), tracked);
    }

    #[test]
    fn css_changes_in_root_page_edit() {
        let path = "/proj/pages/a.tsx";
        let plan = css_change_tick(&[(path, ChangeKind::Modified)], &[], &[path], false);
        assert_css_change_paths(&plan, &[path], &[]);
    }

    #[test]
    fn css_changes_in_root_mdx_edit() {
        let path = "/proj/content/post.mdx";
        let plan = css_change_tick(
            &[(path, ChangeKind::Modified)],
            &[],
            CSS_CHANGE_ALL_PAGES,
            false,
        );
        assert_css_change_paths(&plan, &[path], &[]);
    }

    #[test]
    fn css_changes_in_root_deletion() {
        for path in [
            "/proj/components/Widget.tsx",
            "/proj/src/deleted.tsx",
            "/proj/pages/deleted.tsx",
            "/proj/content/deleted.mdx",
            "/proj/src/removed-directory",
        ] {
            // Only the unknown Content removal takes the conservative page
            // fallback; other removed classes remain narrowly selected.
            let pages = if path == "/proj/content/deleted.mdx" {
                CSS_CHANGE_ALL_PAGES
            } else {
                &[]
            };
            let plan = css_change_tick(&[(path, ChangeKind::Removed)], &[], pages, true);
            assert_css_change_paths(&plan, &[], &[path]);
        }
    }

    #[test]
    fn css_changes_rename_pair() {
        let old = "/proj/content/post.md";
        let new = "/proj/content/renamed.mdx";
        let plan = css_change_tick(
            &[(old, ChangeKind::Removed), (new, ChangeKind::Modified)],
            &[],
            CSS_CHANGE_ALL_PAGES,
            true,
        );
        assert_css_change_paths(&plan, &[new], &[old]);
    }

    #[test]
    fn css_changes_created_known_content_is_upserted_once() {
        let path = "/proj/content/known.mdx";
        let plan = css_change_tick(
            &[(path, ChangeKind::Created), (path, ChangeKind::Modified)],
            &[path],
            CSS_CHANGE_ALL_PAGES,
            false,
        );
        assert!(plan.content_narrowing.as_ref().unwrap().fan_out_safe);
        assert_css_change_paths(&plan, &[path], &[]);
    }

    #[test]
    fn css_changes_created_directory_is_upserted() {
        let path = "/proj/content/new-dir";
        let plan = css_change_tick(
            &[(path, ChangeKind::Created)],
            &[],
            CSS_CHANGE_ALL_PAGES,
            false,
        );
        assert_css_change_paths(&plan, &[path], &[]);
    }

    #[test]
    fn css_changes_removed_and_created_keep_both_sets() {
        let directory = "/proj/content/nested";
        let child = "/proj/content/nested/post.mdx";
        let both = "/proj/content/recreated.mdx";
        let plan = css_change_tick(
            &[
                (child, ChangeKind::Created),
                (directory, ChangeKind::Removed),
                (both, ChangeKind::Removed),
                (both, ChangeKind::Created),
            ],
            &[child, both],
            CSS_CHANGE_ALL_PAGES,
            true,
        );
        assert!(!plan.content_narrowing.as_ref().unwrap().fan_out_safe);
        assert_css_change_paths(&plan, &[child, both], &[directory, both]);
    }

    #[test]
    fn css_changes_external_override_keeps_upsert() {
        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let hook: ExternalInvalidationHook = Arc::new(|_| Some(vec![pid("/proj/pages/a.tsx")]));
        let orch = make_orch_with_external_hook(pipeline, hook);
        let path = "/srv/shared/post.mdx";
        let dist = tempfile::tempdir().unwrap();
        orch.tick_with_kinds(
            vec![(PathBuf::from(path), ChangeKind::Modified)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();
        let plans = applies.lock().unwrap();
        assert_eq!(plans.len(), 1);
        assert!(!plans[0].rerun_css);
        assert_eq!(
            plans[0].pages,
            PageSelection::Specific([pid("/proj/pages/a.tsx")].into())
        );
        assert_css_change_paths(&plans[0], &[path], &[]);
    }

    #[test]
    fn css_changes_global_preserves_prior_current_remaining_and_removed_paths() {
        let before = "/proj/content/post.mdx";
        let global = "/proj/zfb.config.ts";
        let after = "/proj/public/logo.png";
        let removed = "/proj/components/Widget.tsx";
        let plan = css_change_tick(
            &[
                (before, ChangeKind::Modified),
                (global, ChangeKind::Modified),
                (after, ChangeKind::Modified),
                (removed, ChangeKind::Removed),
            ],
            &[],
            CSS_CHANGE_ALL_PAGES,
            true,
        );
        assert_css_change_paths(&plan, &[before, global, after], &[removed]);
    }

    #[test]
    fn css_changes_record_all_classes_without_changing_noop_skips() {
        let paths = [
            ("/proj/pages/a.tsx", PathClass::Page),
            ("/proj/components/Header.tsx", PathClass::Module),
            ("/proj/content/post.mdx", PathClass::Content),
            ("/proj/data/value.json", PathClass::Data),
            ("/proj/styles/main.css", PathClass::Style),
            ("/proj/public/logo.png", PathClass::Asset),
            ("/proj/unknown", PathClass::Unclassified),
            ("/srv/shared/unknown", PathClass::External),
            ("/proj/zfb.config.ts", PathClass::Global),
        ];
        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let orch = make_orch(pipeline);
        let dist = tempfile::tempdir().unwrap();
        for (path, class) in paths {
            assert_eq!(
                classify_change_with_content_roots(
                    std::path::Path::new(path),
                    std::path::Path::new("/proj"),
                    &[],
                    |path| orch.graph().lock().unwrap().is_global(path),
                ),
                class
            );
            let plan = orch.plan_for_changes([path]);
            assert_css_change_paths(&plan, &[path], &[]);
            if matches!(class, PathClass::Asset | PathClass::Unclassified) {
                assert!(plan.is_noop());
                for kind in [ChangeKind::Modified, ChangeKind::Removed] {
                    assert!(orch
                        .tick_with_kinds(
                            vec![(PathBuf::from(path), kind)],
                            &noop_ctx(dist.path()),
                            None,
                        )
                        .unwrap()
                        .is_none());
                }
            }
        }
        assert!(applies.lock().unwrap().is_empty());
        let all_paths: Vec<_> = paths.iter().map(|(path, _)| *path).collect();
        let changes: Vec<_> = paths
            .iter()
            .map(|(path, _)| (*path, ChangeKind::Removed))
            .collect();
        // The global deletion makes this tick apply, exposing even the
        // otherwise-noop removed classes to the recording pipeline.
        let plan = css_change_tick(
            &changes,
            &[],
            &["/proj/pages/b.tsx", "/proj/pages/c.tsx"],
            true,
        );
        assert_css_change_paths(&plan, &[], &all_paths);
    }

    /// A tick made exclusively of Modified content files produces the
    /// narrowing hint, carrying the changed paths verbatim, and is
    /// `fan_out_safe` (the eager path may narrow the fan-out).
    #[test]
    fn modified_only_content_tick_produces_fan_out_safe_hint() {
        use zfb_watcher::ChangeKind;
        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let orch = make_orch(pipeline);
        let dist = tempfile::tempdir().unwrap();

        let changed = PathBuf::from("/proj/content/post.md");
        orch.tick_with_kinds(
            vec![(changed.clone(), ChangeKind::Modified)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();

        let plans = applies.lock().unwrap();
        assert_eq!(plans.len(), 1);
        assert_eq!(
            plans[0].content_narrowing,
            Some(crate::plan::ContentNarrowing {
                changed_content: vec![changed],
                fan_out_safe: true,
            }),
            "a Modified-only Content tick must carry the fan-out-safe narrowing hint"
        );
    }

    /// Issue #2190 — a plugin `watchFiles` target that is itself under a
    /// collection root classifies `PathClass::Content` (the root-segment
    /// walk, `policy::classify_change_with_content_roots`), so a
    /// Modified-only tick touching it would otherwise set
    /// `fan_out_safe: true` and the eager path would narrow fan-out to the
    /// watched file's own routes — undoing the `PageSelection::All`
    /// invalidation that virtual-module consumer pages rely on
    /// (prerendered pages importing the virtual module could serve stale
    /// content). See the CONTROL test right below, which pins that a
    /// non-watched sibling content edit is unaffected.
    #[test]
    fn content_classified_plugin_watch_file_tick_is_not_fan_out_safe() {
        use zfb_watcher::ChangeKind;
        let watched = PathBuf::from("/proj/content/watched.md");
        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new(
                "/proj",
                vec![PathBuf::from("pages"), PathBuf::from("content")],
            )
            .with_policy(policy_with_plugin_watch_files([watched.clone()])),
            make_graph(),
            pipeline,
        );
        let dist = tempfile::tempdir().unwrap();

        // Precondition: prove the gate is actually armed for this path, or
        // the assertions below would read as coverage while guarding
        // nothing (the #1581 dead-guard lesson).
        assert!(
            orch.policy().is_plugin_watch_target(&watched),
            "the watched path must be registered as a plugin watch target"
        );

        orch.tick_with_kinds(
            vec![(watched.clone(), ChangeKind::Modified)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();

        let plans = applies.lock().unwrap();
        let plan = plans
            .last()
            .expect("a plugin-watch content tick must produce a plan");
        assert_eq!(
            plan.content_narrowing,
            Some(crate::plan::ContentNarrowing {
                changed_content: vec![watched],
                fan_out_safe: false,
            }),
            "a Modified-only tick touching a Content-classified plugin watch file must NOT \
             be fan-out-safe (#2190) — the pre-tick loader refresh ran this tick, so the \
             eager path must not narrow fan-out to the watched file's own routes"
        );
        match &plan.pages {
            PageSelection::Specific(pages) => {
                let expected: std::collections::BTreeSet<PageId> = [
                    pid("/proj/pages/a.tsx"),
                    pid("/proj/pages/b.tsx"),
                    pid("/proj/pages/c.tsx"),
                ]
                .into_iter()
                .collect();
                assert_eq!(
                    *pages, expected,
                    "a plugin-watch content tick must still invalidate every page (the \
                     resolved form of PageSelection::All) — the narrowing hint alone must \
                     never narrow the plan's own page selection"
                );
            }
            PageSelection::All => unreachable!("resolve_all runs before the pipeline apply"),
        }
    }

    /// CONTROL for the test above (#2190): an identical Modified-only tick
    /// for a sibling content file that is NOT a plugin watch target must
    /// keep `fan_out_safe: true` — pins that the new gate cannot silently
    /// become always-false and regress the narrowing machinery's whole
    /// purpose.
    #[test]
    fn non_watched_sibling_content_tick_stays_fan_out_safe() {
        use zfb_watcher::ChangeKind;
        let watched = PathBuf::from("/proj/content/watched.md");
        let sibling = PathBuf::from("/proj/content/sibling.md");
        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new(
                "/proj",
                vec![PathBuf::from("pages"), PathBuf::from("content")],
            )
            .with_policy(policy_with_plugin_watch_files([watched])),
            make_graph(),
            pipeline,
        );
        let dist = tempfile::tempdir().unwrap();

        orch.tick_with_kinds(
            vec![(sibling.clone(), ChangeKind::Modified)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();

        let plans = applies.lock().unwrap();
        let plan = plans
            .last()
            .expect("a Modified-only content tick must produce a plan");
        assert_eq!(
            plan.content_narrowing,
            Some(crate::plan::ContentNarrowing {
                changed_content: vec![sibling],
                fan_out_safe: true,
            }),
            "a Modified-only tick for a non-watched sibling content file must stay \
             fan-out-safe (#2190 control) — the plugin-watch gate must not fire for paths \
             outside the watch set"
        );
    }

    /// §3 / #1058: a tick mixing a content edit with a module edit must NOT
    /// be `fan_out_safe` — module changes can affect every page's output, so
    /// the eager path must run the full fan-out (G1). It still carries the
    /// edited CONTENT file for the lazy eager basis (the module is excluded),
    /// so a body edit's own route can eager-render even in a mixed tick.
    #[test]
    fn mixed_tick_with_module_trigger_is_not_fan_out_safe() {
        use zfb_watcher::ChangeKind;
        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let orch = make_orch(pipeline);
        let dist = tempfile::tempdir().unwrap();

        orch.tick_with_kinds(
            vec![
                (PathBuf::from("/proj/content/post.md"), ChangeKind::Modified),
                (
                    PathBuf::from("/proj/components/Header.tsx"),
                    ChangeKind::Modified,
                ),
            ],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();

        let plans = applies.lock().unwrap();
        assert_eq!(plans.len(), 1);
        assert_eq!(
            plans[0].content_narrowing,
            Some(crate::plan::ContentNarrowing {
                // Only the content file — the module is not content-class.
                changed_content: vec![PathBuf::from("/proj/content/post.md")],
                fan_out_safe: false,
            }),
            "a mixed content+module tick must not be fan-out-safe (G1), but still \
             carries the edited content for the lazy eager basis (#1058)"
        );
    }

    /// #1058: a `Created` for an already-KNOWN content source (the graph
    /// has consumers — here `post.md` feeds `c.tsx`) is a spurious FSEvents
    /// coalescing artifact for an in-place edit, so it is normalized to
    /// `Modified` at the top of the tick. The tick is then a pure in-place
    /// content edit → `fan_out_safe`, exactly as a real `Modified` would be.
    #[test]
    fn spurious_created_on_known_content_normalizes_to_modified() {
        use zfb_watcher::ChangeKind;
        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let orch = make_orch(pipeline);
        let dist = tempfile::tempdir().unwrap();

        let post = PathBuf::from("/proj/content/post.md"); // known: consumers c.tsx
        orch.tick_with_kinds(
            vec![(post.clone(), ChangeKind::Created)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();

        let plans = applies.lock().unwrap();
        assert_eq!(plans.len(), 1);
        assert_eq!(
            plans[0].content_narrowing,
            Some(crate::plan::ContentNarrowing {
                changed_content: vec![post],
                fan_out_safe: true,
            }),
            "a Created for a known content source is normalized to a fan-out-safe edit (#1058)"
        );
    }

    /// Build an orchestrator whose policy carries a live known-content
    /// registry (issue #1581), pre-seeded with `known`.
    fn make_orch_with_known_content<P: AssetPipeline>(
        pipeline: P,
        known: &[&str],
    ) -> (BuildOrchestrator<P>, crate::policy::KnownContentEntries) {
        let registry = crate::policy::KnownContentEntries::default();
        registry.insert_many(known.iter().map(PathBuf::from));
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new(
                "/proj",
                vec![PathBuf::from("pages"), PathBuf::from("content")],
            )
            .with_policy(GranularityPolicy::default().with_known_content(registry.clone())),
            make_graph(),
            pipeline,
        );
        (orch, registry)
    }

    #[test]
    fn known_page_created_uses_modified_plan_and_unknown_created_discovers() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let registry = crate::policy::KnownPageSources::default();
        let known = PathBuf::from("/proj/pages/known.tsx");
        registry.replace([known.clone()]);
        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new("/proj", vec![PathBuf::from("pages")])
                .with_policy(GranularityPolicy::default().with_known_pages(registry.clone())),
            make_graph(),
            pipeline,
        );
        let discoveries = Arc::new(AtomicUsize::new(0));
        let count = discoveries.clone();
        let discover: DiscoveryHook = Arc::new(move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(DiscoveryOutcome::default())
        });
        let dist = tempfile::tempdir().unwrap();
        orch.tick_with_kinds(
            vec![(known.clone(), ChangeKind::Created)],
            &noop_ctx(dist.path()),
            Some(&discover),
        )
        .unwrap();
        assert_eq!(
            discoveries.load(Ordering::SeqCst),
            0,
            "a known page must bypass discovery"
        );
        assert!(
            applies.lock().unwrap()[0].content_narrowing.is_none(),
            "page edits never enter content narrowing"
        );
        orch.tick_with_kinds(
            vec![(known.clone(), ChangeKind::Modified)],
            &noop_ctx(dist.path()),
            Some(&discover),
        )
        .unwrap();
        let plans = applies.lock().unwrap();
        assert_eq!(
            plans[0].pages, plans[1].pages,
            "normalized Created follows the Modified page selection"
        );
        assert_eq!(plans[0].ssr_reload_needed, plans[1].ssr_reload_needed);
        drop(plans);
        orch.tick_with_kinds(
            vec![(PathBuf::from("/proj/pages/new.tsx"), ChangeKind::Created)],
            &noop_ctx(dist.path()),
            Some(&discover),
        )
        .unwrap();
        assert_eq!(
            discoveries.load(Ordering::SeqCst),
            1,
            "unknown page must enter discovery"
        );
    }

    #[test]
    fn failed_known_page_created_can_recover_on_created_without_discovery() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        #[derive(Clone)]
        struct FailOnce(Arc<AtomicUsize>);
        impl AssetPipeline for FailOnce {
            fn apply(&self, _: &RebuildPlan, _: &BuildContext) -> Result<BuildOutcome> {
                if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                    anyhow::bail!("invalid page scanner candidate");
                }
                Ok(BuildOutcome::default())
            }
        }
        let page = PathBuf::from("/proj/pages/known.tsx");
        let registry = crate::policy::KnownPageSources::default();
        registry.replace([page.clone()]);
        let attempts = Arc::new(AtomicUsize::new(0));
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new("/proj", vec![PathBuf::from("pages")])
                .with_policy(GranularityPolicy::default().with_known_pages(registry.clone())),
            make_graph(),
            FailOnce(attempts.clone()),
        );
        let discoveries = Arc::new(AtomicUsize::new(0));
        let count = discoveries.clone();
        let discover: DiscoveryHook = Arc::new(move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(DiscoveryOutcome::default())
        });
        let dist = tempfile::tempdir().unwrap();
        assert!(orch
            .tick_with_kinds(
                vec![(page.clone(), ChangeKind::Created)],
                &noop_ctx(dist.path()),
                Some(&discover)
            )
            .is_err());
        assert!(
            registry.contains(&page),
            "failure retains last successful page membership"
        );
        assert!(orch
            .tick_with_kinds(
                vec![(page, ChangeKind::Created)],
                &noop_ctx(dist.path()),
                Some(&discover)
            )
            .is_ok());
        assert_eq!(discoveries.load(Ordering::SeqCst), 0);
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn failed_unknown_created_rediscovers_on_modified_without_graph_consumer() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let registry = crate::policy::KnownPageSources::default();
        let page = PathBuf::from("/proj/pages/new.tsx");
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new("/proj", vec![PathBuf::from("pages")])
                .with_policy(GranularityPolicy::default().with_known_pages(registry.clone())),
            make_graph(),
            CountingPipeline::default(),
        );
        let attempts = Arc::new(AtomicUsize::new(0));
        let count = attempts.clone();
        let discover: DiscoveryHook = Arc::new(move |_| {
            if count.fetch_add(1, Ordering::SeqCst) == 0 {
                anyhow::bail!("discovery scanner candidate failed");
            }
            Ok(DiscoveryOutcome {
                renderer_reloaded: true,
                ..DiscoveryOutcome::default()
            })
        });
        let dist = tempfile::tempdir().unwrap();
        assert!(orch
            .tick_with_kinds(
                vec![(page.clone(), ChangeKind::Created)],
                &noop_ctx(dist.path()),
                Some(&discover)
            )
            .is_err());
        assert!(!registry.contains(&page));
        assert!(orch
            .tick_with_kinds(
                vec![(page, ChangeKind::Modified)],
                &noop_ctx(dist.path()),
                Some(&discover)
            )
            .is_ok());
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn unknown_modified_page_with_graph_consumer_rediscovers_then_becomes_known() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        // make_graph() already contains this PageId. A graph consumer does
        // not prove publication into the live route-table page_sources set.
        let page = PathBuf::from("/proj/pages/a.tsx");
        let registry = crate::policy::KnownPageSources::default();
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new("/proj", vec![PathBuf::from("pages")])
                .with_policy(GranularityPolicy::default().with_known_pages(registry.clone())),
            make_graph(),
            CountingPipeline::default(),
        );
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let published = registry.clone();
        let page_for_hook = page.clone();
        let discover: DiscoveryHook = Arc::new(move |paths| {
            assert_eq!(paths.created, std::slice::from_ref(&page_for_hook));
            assert!(paths.removed.is_empty());
            if count.fetch_add(1, Ordering::SeqCst) == 0 {
                anyhow::bail!("candidate route scan failed");
            }
            // Model the last-successful route-table publication. The real
            // publication seam is exercised by the process regression.
            published.replace([page_for_hook.clone()]);
            Ok(DiscoveryOutcome {
                renderer_reloaded: true,
                ..DiscoveryOutcome::default()
            })
        });
        let dist = tempfile::tempdir().unwrap();
        assert!(orch
            .tick_with_kinds(
                vec![(page.clone(), ChangeKind::Modified)],
                &noop_ctx(dist.path()),
                Some(&discover)
            )
            .is_err());
        assert!(!registry.contains(&page));
        assert!(orch
            .tick_with_kinds(
                vec![(page.clone(), ChangeKind::Modified)],
                &noop_ctx(dist.path()),
                Some(&discover)
            )
            .is_ok());
        assert!(registry.contains(&page));
        orch.tick_with_kinds(
            vec![(page, ChangeKind::Modified)],
            &noop_ctx(dist.path()),
            Some(&discover),
        )
        .unwrap();
        orch.tick_with_kinds(
            vec![(
                PathBuf::from("/proj/components/Header.tsx"),
                ChangeKind::Modified,
            )],
            &noop_ctx(dist.path()),
            Some(&discover),
        )
        .unwrap();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "known pages and non-page edits do not rediscover"
        );
    }

    #[test]
    fn removed_page_purges_before_created_in_either_order() {
        for remove_ancestor in [false, true] {
            for reverse in [false, true] {
                let registry = crate::policy::KnownPageSources::default();
                let known = PathBuf::from("/proj/pages/nested/known.tsx");
                let unrelated = PathBuf::from("/proj/pages/other.tsx");
                registry.replace([known.clone(), unrelated.clone()]);
                let orch = BuildOrchestrator::new(
                    OrchestratorConfig::new("/proj", vec![PathBuf::from("pages")]).with_policy(
                        GranularityPolicy::default().with_known_pages(registry.clone()),
                    ),
                    make_graph(),
                    CountingPipeline::default(),
                );
                let discoveries = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                let count = discoveries.clone();
                let discover: DiscoveryHook = Arc::new(move |_| {
                    count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(DiscoveryOutcome::default())
                });
                let removed = if remove_ancestor {
                    PathBuf::from("/proj/pages/nested")
                } else {
                    known.clone()
                };
                let mut changes = vec![
                    (removed, ChangeKind::Removed),
                    (known.clone(), ChangeKind::Created),
                ];
                if reverse {
                    changes.reverse();
                }
                let dist = tempfile::tempdir().unwrap();
                orch.tick_with_kinds(changes, &noop_ctx(dist.path()), Some(&discover))
                    .unwrap();
                assert_eq!(discoveries.load(std::sync::atomic::Ordering::SeqCst), 1);
                assert!(!registry.contains(&known));
                assert!(registry.contains(&unrelated));
            }
        }
    }

    #[test]
    fn removed_page_failed_discovery_keeps_purge_until_successful_publication() {
        let page = PathBuf::from("/proj/pages/known.tsx");
        let other = PathBuf::from("/proj/pages/other.tsx");
        let registry = crate::policy::KnownPageSources::default();
        registry.replace([page.clone(), other.clone()]);
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new("/proj", vec![PathBuf::from("pages")])
                .with_policy(GranularityPolicy::default().with_known_pages(registry.clone())),
            make_graph(),
            CountingPipeline::default(),
        );
        let discover: DiscoveryHook = Arc::new(|_| anyhow::bail!("candidate scanner failed"));
        let dist = tempfile::tempdir().unwrap();
        orch.tick_with_kinds(
            vec![(page.clone(), ChangeKind::Removed)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();
        assert!(!registry.contains(&page));
        assert!(registry.contains(&other));
        assert!(orch
            .tick_with_kinds(
                vec![(page.clone(), ChangeKind::Created)],
                &noop_ctx(dist.path()),
                Some(&discover)
            )
            .is_err());
        assert!(
            !registry.contains(&page),
            "a failed candidate cannot restore removed membership"
        );
        assert!(registry.contains(&other), "unrelated known pages survive");
        let success: DiscoveryHook = Arc::new(|_| {
            Ok(DiscoveryOutcome {
                renderer_reloaded: true,
                ..DiscoveryOutcome::default()
            })
        });
        orch.tick_with_kinds(
            vec![(page.clone(), ChangeKind::Created)],
            &noop_ctx(dist.path()),
            Some(&success),
        )
        .unwrap();
        // Publication is owned by DevRenderSession, not raw event paths.
        assert!(!registry.contains(&page));
        registry.replace([page.clone(), other]);
        assert!(registry.contains(&page));
    }

    /// #1581 — the regression this issue is about. `other.md` is a content
    /// entry with NO graph reverse edge (`consumers_of` is `None`), which is
    /// the state of EVERY collection entry on a cold `zfb dev` boot: the only
    /// `DepKind::Content` writer is the discovery hook, and it fires just for
    /// newly-created files. #1058's graph-keyed normalization therefore never
    /// fired for a pre-existing entry, so the first macOS FSEvents-coalesced
    /// `Created` for it lost the whole tick's #958 eager narrowing.
    ///
    /// With the entry in the known-content registry the `Created` is now
    /// recognized as the artifact it is and normalized to `Modified` →
    /// `fan_out_safe`, WITHOUT the graph needing any Content edge.
    #[test]
    fn edge_less_known_boot_entry_created_normalizes_to_modified() {
        use zfb_watcher::ChangeKind;
        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        // `other.md` deliberately has no consumers in `make_graph()`.
        let (orch, _registry) = make_orch_with_known_content(pipeline, &["/proj/content/other.md"]);
        let dist = tempfile::tempdir().unwrap();

        let boot_entry = PathBuf::from("/proj/content/other.md");
        orch.tick_with_kinds(
            vec![(boot_entry.clone(), ChangeKind::Created)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();

        let plans = applies.lock().unwrap();
        assert_eq!(plans.len(), 1);
        assert_eq!(
            plans[0].content_narrowing,
            Some(crate::plan::ContentNarrowing {
                changed_content: vec![boot_entry],
                fan_out_safe: true,
            }),
            "a Created for a registry-known boot entry must normalize to a \
             fan-out-safe edit even though the graph has no Content edge for it"
        );
    }

    /// #1581 — the discrimination that keeps discovery working: a file the
    /// registry does NOT know is genuinely new, so it stays `Created` and
    /// still poisons the strict gate (routing it through the discovery
    /// regime that must establish its routes).
    #[test]
    fn genuinely_new_entry_absent_from_registry_stays_created() {
        use zfb_watcher::ChangeKind;
        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        // Registry knows `other.md`, but the tick creates `brand-new.md`.
        let (orch, _registry) = make_orch_with_known_content(pipeline, &["/proj/content/other.md"]);
        let dist = tempfile::tempdir().unwrap();

        let brand_new = PathBuf::from("/proj/content/brand-new.md");
        orch.tick_with_kinds(
            vec![(brand_new.clone(), ChangeKind::Created)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();

        let plans = applies.lock().unwrap();
        assert_eq!(plans.len(), 1);
        assert!(
            !plans[0]
                .content_narrowing
                .as_ref()
                .expect("content narrowing hint")
                .fan_out_safe,
            "a Created for a file the registry has never seen is genuinely new \
             and must NOT be normalized — it belongs to the discovery regime"
        );
    }

    /// A renderer-refreshing discovery hook is itself a pipeline-worthy
    /// event. Even when the changed path has no graph consumers and the
    /// ordinary plan is empty, the refresh must reach `apply` exactly once so
    /// the caller can close its publication boundary for this tick.
    #[test]
    fn renderer_refresh_discovery_forces_one_apply_for_empty_plan() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use zfb_watcher::ChangeKind;

        let pipeline = CountingPipeline::default();
        let applies = Arc::clone(&pipeline.applies);
        let discovery_calls = Arc::new(AtomicUsize::new(0));
        let discovery_calls_for_hook = Arc::clone(&discovery_calls);
        let created = PathBuf::from("/proj/unclassified/new.bin");
        let created_for_hook = created.clone();
        let discover: DiscoveryHook = Arc::new(move |paths| {
            assert_eq!(paths.created, std::slice::from_ref(&created_for_hook));
            assert!(paths.removed.is_empty());
            discovery_calls_for_hook.fetch_add(1, Ordering::SeqCst);
            Ok(DiscoveryOutcome {
                renderer_reloaded: true,
                ..DiscoveryOutcome::default()
            })
        });
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new(
                "/proj",
                vec![PathBuf::from("pages"), PathBuf::from("content")],
            ),
            make_graph(),
            pipeline,
        );
        let dist = tempfile::tempdir().unwrap();

        let outcome = orch
            .tick_with_kinds(
                vec![(created, ChangeKind::Created)],
                &noop_ctx(dist.path()),
                Some(&discover),
            )
            .unwrap();

        assert!(outcome.is_some(), "renderer refresh must force an apply");
        assert_eq!(
            discovery_calls.load(Ordering::SeqCst),
            1,
            "one change batch must invoke discovery exactly once"
        );
        let plans = applies.lock().unwrap();
        assert_eq!(
            plans.len(),
            1,
            "forced refresh must not duplicate the apply"
        );
        assert!(plans[0].renderer_fresh);
        assert!(plans[0].pages.is_empty());
        assert!(!plans[0].rerun_css);
        assert!(!plans[0].rerun_islands);
        assert!(!plans[0].rerun_client_scripts);
        assert!(!plans[0].ssr_reload_needed);
    }

    /// A discovery result that did not refresh the renderer must retain the
    /// existing no-op behavior; only the precise successful refresh result
    /// may force an otherwise empty plan through the pipeline.
    #[test]
    fn discovery_without_renderer_refresh_keeps_empty_plan_a_noop() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use zfb_watcher::ChangeKind;

        let pipeline = CountingPipeline::default();
        let applies = Arc::clone(&pipeline.applies);
        let discovery_calls = Arc::new(AtomicUsize::new(0));
        let discovery_calls_for_hook = Arc::clone(&discovery_calls);
        let discover: DiscoveryHook = Arc::new(move |_| {
            discovery_calls_for_hook.fetch_add(1, Ordering::SeqCst);
            Ok(DiscoveryOutcome::default())
        });
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new(
                "/proj",
                vec![PathBuf::from("pages"), PathBuf::from("content")],
            ),
            make_graph(),
            pipeline,
        );
        let dist = tempfile::tempdir().unwrap();

        let outcome = orch
            .tick_with_kinds(
                vec![(
                    PathBuf::from("/proj/unclassified/new.bin"),
                    ChangeKind::Created,
                )],
                &noop_ctx(dist.path()),
                Some(&discover),
            )
            .unwrap();

        assert!(outcome.is_none());
        assert_eq!(discovery_calls.load(Ordering::SeqCst), 1);
        assert!(applies.lock().unwrap().is_empty());
    }

    /// #1581 — delete→recreate must still re-discover. A `Removed` purges the
    /// path from the registry, so the NEXT tick's `Created` for it is treated
    /// as genuinely new again rather than as an in-place-edit artifact.
    #[test]
    fn removed_entry_is_purged_so_a_later_recreate_still_discovers() {
        use zfb_watcher::ChangeKind;
        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let (orch, registry) = make_orch_with_known_content(pipeline, &["/proj/content/other.md"]);
        let dist = tempfile::tempdir().unwrap();

        let entry = PathBuf::from("/proj/content/other.md");
        assert!(registry.contains(&entry), "precondition: seeded as known");

        // Tick 1 — the file is deleted.
        orch.tick_with_kinds(
            vec![(entry.clone(), ChangeKind::Removed)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();
        assert!(
            !registry.contains(&entry),
            "a Removed must purge the path from the known-content registry"
        );

        // Tick 2 — it comes back. It is new again, so it must not normalize.
        orch.tick_with_kinds(
            vec![(entry.clone(), ChangeKind::Created)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();

        let plans = applies.lock().unwrap();
        assert!(
            !plans[1]
                .content_narrowing
                .as_ref()
                .expect("content narrowing hint")
                .fan_out_safe,
            "after a delete, a recreate must route through discovery again — \
             not be mistaken for a spurious FSEvents Created"
        );
    }

    /// #1581 — the purge must run BEFORE the normalization, not after: the
    /// watcher can batch a removed DIRECTORY and a `Created` for a file
    /// beneath it into the SAME tick. Purging afterwards would let the child
    /// normalize to `Modified` off a registry entry that is already dead.
    #[test]
    fn removed_directory_purges_descendants_before_normalizing_same_tick() {
        use zfb_watcher::ChangeKind;
        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let (orch, registry) =
            make_orch_with_known_content(pipeline, &["/proj/content/nested/x.md"]);
        let dist = tempfile::tempdir().unwrap();

        let dir = PathBuf::from("/proj/content/nested");
        let child = PathBuf::from("/proj/content/nested/x.md");
        orch.tick_with_kinds(
            vec![
                (dir, ChangeKind::Removed),
                (child.clone(), ChangeKind::Created),
            ],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();

        assert!(
            !registry.contains(&child),
            "removing a directory must purge its descendants from the registry"
        );
        let plans = applies.lock().unwrap();
        assert!(
            !plans[0]
                .content_narrowing
                .as_ref()
                .expect("content narrowing hint")
                .fan_out_safe,
            "the same-tick Created under a removed directory must NOT normalize \
             — the purge runs first, so the child is no longer known"
        );
    }

    /// #1058: a `Created` for a GENUINELY-NEW content file (`other.md` — no
    /// reverse edge in the graph) is NOT normalized — it stays `Created` for
    /// the discovery regime, so it poisons the strict gate (`!fan_out_safe`).
    /// It is still carried in the lazy eager basis (harmless: it has no
    /// routes yet, so the downstream route-table match renders nothing eager
    /// for it).
    #[test]
    fn unknown_created_file_is_not_fan_out_safe() {
        use zfb_watcher::ChangeKind;
        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let orch = make_orch(pipeline);
        let dist = tempfile::tempdir().unwrap();

        let new_file = PathBuf::from("/proj/content/other.md"); // unknown / new
        let known = PathBuf::from("/proj/content/post.md"); // known: consumers c.tsx
        orch.tick_with_kinds(
            vec![
                (new_file.clone(), ChangeKind::Created),
                (known.clone(), ChangeKind::Modified),
            ],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();

        let plans = applies.lock().unwrap();
        assert_eq!(plans.len(), 1);
        let narrowing = plans[0]
            .content_narrowing
            .as_ref()
            .expect("tick carries the lazy eager basis");
        assert!(
            !narrowing.fan_out_safe,
            "a genuinely-new Created file poisons the strict gate (G1)"
        );
        assert!(narrowing.changed_content.contains(&new_file));
        assert!(narrowing.changed_content.contains(&known));
    }

    /// #1058: a `Removed` content file is excluded from the lazy eager basis
    /// (it runs the prune regime, not an eager render) and poisons the strict
    /// gate. The Modified sibling still carries the basis.
    #[test]
    fn removed_content_excluded_from_lazy_basis() {
        use zfb_watcher::ChangeKind;
        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let orch = make_orch(pipeline);
        let dist = tempfile::tempdir().unwrap();

        let removed = PathBuf::from("/proj/content/other.md");
        let edited = PathBuf::from("/proj/content/post.md"); // known: consumers c.tsx
        orch.tick_with_kinds(
            vec![
                (edited.clone(), ChangeKind::Modified),
                (removed.clone(), ChangeKind::Removed),
            ],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();

        let plans = applies.lock().unwrap();
        assert_eq!(plans.len(), 1);
        let narrowing = plans[0]
            .content_narrowing
            .as_ref()
            .expect("tick carries the lazy eager basis");
        assert!(
            !narrowing.fan_out_safe,
            "a Removed change poisons the strict gate (G1)"
        );
        assert!(narrowing.changed_content.contains(&edited));
        assert!(
            !narrowing.changed_content.contains(&removed),
            "a Removed content file is excluded from the lazy eager basis"
        );
    }

    /// Regression for zfb#642 / #644 — `zfb dev` 404'd every route on a
    /// fresh boot because nothing rendered pages into the dev cache until
    /// the user edited a file: `run()` is watcher-driven and there was no
    /// eager initial render. `initial_build` closes that gap.
    ///
    /// This drives the REAL [`DevAssetPipeline`] (not a stub) so the test
    /// exercises the actual render → atomic-write path the dev server
    /// reads back from disk. A stub `render_pages` returns one
    /// `RenderedPage` per requested page id (no V8 needed). The assertion
    /// is the capability the pre-fix code lacked: with ZERO file-change
    /// events, `initial_build` resolves `PageSelection::All` against the
    /// seeded graph, renders every page, and writes its HTML to
    /// `dist_root`.
    ///
    /// Falsifiability: the pre-fix orchestrator had no `initial_build`;
    /// the only render entry point was `tick`/`run`, both gated on a file
    /// change. A no-op initial build (or one that resolved to zero pages)
    /// makes `pages_rendered == 0` and leaves the dist dir empty, failing
    /// every assertion below.
    #[test]
    fn initial_build_renders_all_seeded_pages_with_no_file_events() {
        use crate::pipeline::dev::DevAssetPipeline;
        use crate::pipeline::{BuildContext, RelDistPath, RenderedPage};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tempfile::tempdir;

        // Seed the graph exactly as `dev.rs` does: one zero-dep page node
        // per route the router scan discovered, with NO reverse edges yet
        // (the cold-start state).
        let mut g = DependencyGraph::new();
        let seeded = [
            "pages/index.tsx",
            "pages/about.md",
            "pages/posts/[slug].tsx",
        ];
        for p in seeded {
            g.upsert(PageDeps::new(pid(p), vec![]));
        }
        let graph = Arc::new(Mutex::new(g));

        let dist = tempdir().expect("tempdir");
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new("/proj", vec![PathBuf::from("pages")]),
            graph,
            DevAssetPipeline::new(),
        );

        // Stub renderer: emit one RenderedPage per requested page id,
        // writing each to a deterministic `<id>.html`. Records how many
        // pages it was asked to render so we can prove the initial build
        // drove a non-empty render (and didn't just no-op).
        let render_calls = Arc::new(AtomicUsize::new(0));
        let render_calls_cb = render_calls.clone();
        let ctx = BuildContext {
            dist_root: dist.path().to_path_buf(),
            render_pages: Arc::new(move |pages: &[PageId], _narrowing| {
                render_calls_cb.fetch_add(pages.len(), Ordering::SeqCst);
                Ok(pages
                    .iter()
                    .enumerate()
                    .map(|(i, page)| RenderedPage {
                        page: page.clone(),
                        output_path: RelDistPath::new(format!("p{i}.html")).unwrap(),
                        html: format!("<html>{}</html>", page.path().display()),
                        content_type: None,
                    })
                    .collect())
            }),
            run_css: None,
            run_islands: None,
            run_client_scripts: None,
            reload_renderer: None,
        };

        // The whole point: no file-change events are passed. Pre-fix this
        // capability did not exist; the dev cache stayed empty until an
        // edit. `initial_build` renders everything up front.
        let outcome = orch
            .initial_build(&ctx)
            .expect("initial_build must succeed")
            .expect("a graph with pages must render at least one page");

        assert_eq!(
            outcome.pages_rendered,
            seeded.len(),
            "initial build must render every seeded page; got {}",
            outcome.pages_rendered,
        );
        assert_eq!(
            render_calls.load(Ordering::SeqCst),
            seeded.len(),
            "the render callback must be asked for every seeded page",
        );

        // The pipeline must have written the HTML to disk — this is what
        // the dev server's `read_from_dist` fallback serves. An empty
        // dist dir is the exact pre-fix 404 symptom.
        let written: Vec<_> = std::fs::read_dir(dist.path())
            .expect("dist dir readable")
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().map(|x| x == "html").unwrap_or(false))
            .collect();
        assert_eq!(
            written.len(),
            seeded.len(),
            "every rendered page must be written to dist for the dev server to serve",
        );
    }

    // ── Client-script rebuild trigger — per-root coverage (issue #979) ────

    /// Editing `pages/analytics.client.ts` must set `rerun_client_scripts`
    /// even though the file classifies as `PathClass::Page` (not Module).
    ///
    /// This is the BLOCKING acceptance test for the pages/ root: without the
    /// post-match `is_client_script_candidate` check in `plan_for_changes`,
    /// a `pages/*.client.ts` edit would never trigger the client-scripts
    /// rebuild pass. The islands scanner separately excludes these sidecars
    /// from its page-entry triggers.
    #[test]
    fn client_script_edit_under_pages_sets_rerun_client_scripts() {
        let orch = make_orch(CountingPipeline::default());
        let plan = orch.plan_for_changes(vec![PathBuf::from("/proj/pages/analytics.client.ts")]);
        assert!(
            plan.rerun_client_scripts,
            "*.client.ts under pages/ must set rerun_client_scripts"
        );
        // The client-script sidecar is not a scanner page entry.
        assert!(
            !plan.rerun_islands,
            "pages/*.client.ts sidecars must NOT trigger islands reruns"
        );
    }

    /// A removed `pages/*.client.ts` entry is excluded from the ordinary
    /// change fold because deletion must not trigger the unknown-path
    /// All-fallback. The explicit Removed fold must nevertheless rerun the
    /// client-script pass so the vanished entry is removed from the next
    /// publication generation.
    #[test]
    fn removed_client_script_under_pages_sets_rerun_client_scripts() {
        use zfb_watcher::ChangeKind;

        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let orch = make_orch(pipeline);
        let dist = tempfile::tempdir().unwrap();
        let removed = PathBuf::from("/proj/pages/analytics.client.ts");

        orch.tick_with_kinds(
            vec![(removed, ChangeKind::Removed)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();

        let plans = applies.lock().unwrap();
        assert_eq!(plans.len(), 1);
        assert!(
            plans[0].rerun_client_scripts,
            "removing a pages/*.client.ts entry must rerun client scripts"
        );
    }

    /// Editing `components/search-widget.client.ts` must set
    /// `rerun_client_scripts`. (`components/` is also an islands root, so
    /// `rerun_islands` fires here too — but the client-scripts rebuild is
    /// independent.)
    #[test]
    fn client_script_edit_under_components_sets_rerun_client_scripts() {
        let orch = make_orch(CountingPipeline::default());
        let plan = orch.plan_for_changes(vec![PathBuf::from(
            "/proj/components/search-widget.client.ts",
        )]);
        assert!(
            plan.rerun_client_scripts,
            "*.client.ts under components/ must set rerun_client_scripts"
        );
        assert!(
            plan.rerun_islands,
            "components/ is an islands root — rerun_islands must also fire"
        );
    }

    /// Editing `src/my-lib.client.ts` must set `rerun_client_scripts`.
    /// (`src/` is also an islands root, same dual-trigger expectation as
    /// `components/`.)
    #[test]
    fn client_script_edit_under_src_sets_rerun_client_scripts() {
        let orch = make_orch(CountingPipeline::default());
        let plan = orch.plan_for_changes(vec![PathBuf::from("/proj/src/my-lib.client.ts")]);
        assert!(
            plan.rerun_client_scripts,
            "*.client.ts under src/ must set rerun_client_scripts"
        );
        assert!(
            plan.rerun_islands,
            "src/ is an islands root — rerun_islands must also fire"
        );
    }

    /// A regular (non-client) `.tsx` edit under `pages/` must NOT set
    /// `rerun_client_scripts`.
    #[test]
    fn regular_tsx_edit_under_pages_does_not_set_rerun_client_scripts() {
        let orch = make_orch(CountingPipeline::default());
        let plan = orch.plan_for_changes(vec![PathBuf::from("/proj/pages/index.tsx")]);
        assert!(
            !plan.rerun_client_scripts,
            "regular .tsx under pages/ must NOT set rerun_client_scripts"
        );
        assert!(
            plan.rerun_islands,
            "script page edits must rerun boundary discovery"
        );
    }

    #[test]
    fn removed_script_page_reruns_boundary_discovery() {
        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let orch = make_orch(pipeline);
        let dist = tempfile::tempdir().unwrap();

        orch.tick_with_kinds(
            vec![(PathBuf::from("/proj/pages/index.tsx"), ChangeKind::Removed)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();

        let plans = applies.lock().unwrap();
        assert_eq!(plans.len(), 1);
        assert!(
            plans[0].rerun_islands,
            "removing a script page must remove targets from the next registry"
        );
    }

    #[test]
    fn content_edit_and_removal_rebuild_client_identity_with_ssr() {
        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let config = OrchestratorConfig::new("/proj", vec![])
            .with_policy(GranularityPolicy::default().with_browser_graph_refresh());
        let orch = BuildOrchestrator::new(config, make_graph(), pipeline);
        for path in ["/proj/content/post.mdx", "/proj/content/post.md"] {
            let plan = orch.plan_for_changes([PathBuf::from(path)]);
            assert!(plan.rerun_islands, "content may affect the browser graph");
            assert!(plan.ssr_reload_needed);
        }
        let dist = tempfile::tempdir().unwrap();
        orch.tick_with_kinds(
            vec![(PathBuf::from("/proj/content/post.mdx"), ChangeKind::Removed)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();
        let plans = applies.lock().unwrap();
        assert!(plans.last().unwrap().rerun_islands);
        assert!(plans.last().unwrap().ssr_reload_needed);
    }

    #[test]
    fn browser_graph_refresh_covers_data_resources_and_external_inputs() {
        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let config = OrchestratorConfig::new("/proj", vec![])
            .with_policy(GranularityPolicy::default().with_browser_graph_refresh());
        let orch = BuildOrchestrator::new(config, make_graph(), pipeline);
        for path in [
            "/proj/data/value.json",
            "/proj/public/logo.png",
            "/proj/lib/value.custom",
            "/linked/package/value.js",
            "/proj/styles/theme.css",
        ] {
            let plan = orch.plan_for_changes([PathBuf::from(path)]);
            assert!(plan.rerun_islands && plan.ssr_reload_needed, "{path}");
        }
        let dist = tempfile::tempdir().unwrap();
        orch.tick_with_kinds(
            vec![(PathBuf::from("/proj/data/value.json"), ChangeKind::Removed)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();
        let plans = applies.lock().unwrap();
        assert!(plans.last().unwrap().rerun_islands);
        assert!(plans.last().unwrap().ssr_reload_needed);
    }

    /// #5360 — the plan `zfb dev` folds for one watcher tick.
    fn browser_refresh_tick_plan(
        policy: GranularityPolicy,
        changes: Vec<(PathBuf, ChangeKind)>,
    ) -> RebuildPlan {
        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let config = OrchestratorConfig::new("/proj", vec![])
            .with_policy(policy.with_browser_graph_refresh());
        let orch = BuildOrchestrator::new(config, make_graph(), pipeline);
        let dist = tempfile::tempdir().unwrap();
        orch.tick_with_kinds(changes, &noop_ctx(dist.path()), None)
            .unwrap();
        let plans = applies.lock().unwrap();
        plans.last().cloned().expect("the tick applies")
    }

    /// #5360 — a dependency registry after the first SSR bundle published
    /// its module graph (`ssr_deps`).
    fn published_deps(
        ssr_deps: impl IntoIterator<Item = PathBuf>,
    ) -> crate::policy::RawImportInvalidation {
        let invalidation = crate::policy::RawImportInvalidation::default();
        invalidation.replace_ssr_module_deps(ssr_deps);
        invalidation
    }

    fn published() -> GranularityPolicy {
        GranularityPolicy::default().with_raw_import_invalidation(published_deps([]))
    }

    fn change(path: &str, kind: ChangeKind) -> (PathBuf, ChangeKind) {
        (PathBuf::from(path), kind)
    }

    fn refreshes(plan: &RebuildPlan) -> bool {
        plan.rerun_islands && plan.ssr_reload_needed
    }

    /// #5360 — a plain stylesheet no bundle reads (the CSS entry and its
    /// `@import`s) re-runs only the CSS pass when it is edited in place.
    #[test]
    fn a_stylesheet_only_the_css_pass_reads_reruns_only_css_5360() {
        for path in ["/proj/styles/global.css", "/proj/styles/tokens.css"] {
            let plan =
                browser_refresh_tick_plan(published(), vec![change(path, ChangeKind::Modified)]);
            assert!(plan.rerun_css, "{path}");
            assert!(!plan.rerun_islands, "{path}");
            assert!(!plan.ssr_reload_needed, "{path}");
            assert!(!plan.rerun_client_scripts, "{path}");
            assert!(plan.pages.is_empty(), "{path}");
        }
    }

    /// #5360 — work a failed tick left undone still joins a stylesheet-only
    /// tick, so a CSS edit after a rejected tick retries the carried refresh.
    #[test]
    fn a_stylesheet_only_tick_still_retries_the_failed_tick_carry_5360() {
        #[derive(Default)]
        struct CarryingPipeline {
            applies: Arc<Mutex<Vec<RebuildPlan>>>,
            carry: Mutex<crate::FailedTickCarry>,
        }
        impl AssetPipeline for CarryingPipeline {
            fn apply(&self, plan: &RebuildPlan, _ctx: &BuildContext) -> Result<BuildOutcome> {
                self.applies.lock().unwrap().push(plan.clone());
                Ok(BuildOutcome::default())
            }
            fn defer_failed_tick(&self, carry: crate::FailedTickCarry) {
                self.carry.lock().unwrap().merge(carry);
            }
            fn take_failed_tick_carry(&self) -> crate::FailedTickCarry {
                std::mem::take(&mut *self.carry.lock().unwrap())
            }
        }

        let pipeline = CarryingPipeline::default();
        let applies = pipeline.applies.clone();
        pipeline.defer_failed_tick(crate::FailedTickCarry {
            pages: [pid("/proj/pages/index.tsx")].into_iter().collect(),
            rerun_islands: true,
            rerun_client_scripts: false,
            ssr_reload_needed: true,
        });
        let config = OrchestratorConfig::new("/proj", vec![])
            .with_policy(published().with_browser_graph_refresh());
        let orch = BuildOrchestrator::new(config, make_graph(), pipeline);
        let dist = tempfile::tempdir().unwrap();
        orch.tick_with_kinds(
            vec![change("/proj/styles/global.css", ChangeKind::Modified)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();

        let plan = applies
            .lock()
            .unwrap()
            .last()
            .cloned()
            .expect("the tick applies");
        assert!(plan.rerun_css);
        assert!(plan.rerun_islands, "{plan:?}");
        assert!(plan.ssr_reload_needed, "{plan:?}");
        assert!(
            matches!(&plan.pages, crate::PageSelection::Specific(pages)
                if pages.contains(&pid("/proj/pages/index.tsx"))),
            "{plan:?}"
        );
        assert!(orch.pipeline.take_failed_tick_carry().is_empty());
    }

    /// #5360 — a created or removed stylesheet can change how an import
    /// resolves; `.module.css` feeds the SSR class map; a configured loader
    /// makes the bundles read a stylesheet's bytes; `.CSS` is not the
    /// empty-loader extension.
    #[test]
    fn stylesheet_changes_that_may_reach_a_bundle_keep_the_refresh_5360() {
        let cases = [
            ("/proj/styles/new.css", ChangeKind::Created),
            ("/proj/styles/old.css", ChangeKind::Removed),
            ("/proj/components/card.module.css", ChangeKind::Modified),
            ("/proj/styles/global.CSS", ChangeKind::Modified),
        ];
        for (path, kind) in cases {
            let plan = browser_refresh_tick_plan(published(), vec![change(path, kind)]);
            assert!(refreshes(&plan), "{path} {kind:?}");
        }
        let plan = browser_refresh_tick_plan(
            published().with_bundle_loader_extensions([".txt", ".theme.css"]),
            vec![change("/proj/styles/dark.theme.css", ChangeKind::Modified)],
        );
        assert!(refreshes(&plan));
        let plan = browser_refresh_tick_plan(
            published().with_bundle_loader_extensions([".theme.css"]),
            vec![change("/proj/styles/global.css", ChangeKind::Modified)],
        );
        assert!(!plan.rerun_islands && !plan.ssr_reload_needed);
    }

    /// #5360 — before the first SSR bundle has published its module graph,
    /// nothing tells which stylesheets a module imports.
    #[test]
    fn the_stylesheet_skip_waits_for_the_first_ssr_graph_5360() {
        let plan = browser_refresh_tick_plan(
            GranularityPolicy::default(),
            vec![change("/proj/styles/global.css", ChangeKind::Modified)],
        );
        assert!(refreshes(&plan));
    }

    /// #5360 — a stylesheet edit in the same tick as a module edit leaves
    /// the module's refresh in place.
    #[test]
    fn a_stylesheet_edit_beside_a_module_edit_keeps_the_refresh_5360() {
        let plan = browser_refresh_tick_plan(
            published(),
            vec![
                change("/proj/styles/global.css", ChangeKind::Modified),
                change("/proj/components/Header.tsx", ChangeKind::Modified),
            ],
        );
        assert!(plan.rerun_css && refreshes(&plan));
    }

    /// #5360 — a stylesheet a bundle reads (imported by a module, a `?raw`
    /// target, a worker or sibling input, a plugin watch file) keeps the
    /// whole refresh: its bytes reach the islands build token that the SSR
    /// render embeds, so islands and SSR must move together.
    #[test]
    fn a_stylesheet_a_bundle_reads_keeps_the_refresh_5360() {
        let target = PathBuf::from("/proj/components/card.css");
        let plan_with = |invalidation: crate::policy::RawImportInvalidation| {
            browser_refresh_tick_plan(
                GranularityPolicy::default().with_raw_import_invalidation(invalidation),
                vec![(target.clone(), ChangeKind::Modified)],
            )
        };
        assert!(
            refreshes(&plan_with(published_deps([target.clone()]))),
            "SSR graph"
        );
        type Register = fn(&crate::policy::RawImportInvalidation, PathBuf);
        let sets: [(&str, Register); 5] = [
            ("islands", |set, path| set.replace_islands([path])),
            ("client script", |set, path| {
                set.replace_client_scripts([path])
            }),
            ("client worker", |set, path| {
                set.replace_client_script_workers([path])
            }),
            ("client sibling", |set, path| {
                set.replace_client_script_siblings([path])
            }),
            ("plugin watch", |set, path| {
                set.replace_plugin_watch_files([path])
            }),
        ];
        for (name, register) in sets {
            let invalidation = published_deps([]);
            register(&invalidation, target.clone());
            assert!(refreshes(&plan_with(invalidation)), "{name}");
        }
    }

    /// #5360 — a `?raw` stylesheet reached through a symlink: an edit
    /// reported at the link or at its target keeps the whole refresh, because
    /// the islands and SSR sets hold both spellings.
    #[cfg(unix)]
    #[test]
    fn a_raw_stylesheet_behind_a_symlink_keeps_the_refresh_5360() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("shared/snippet.css");
        std::fs::create_dir_all(real.parent().unwrap()).unwrap();
        std::fs::write(&real, ".raw { color: blue; }").unwrap();
        let link_dir = dir.path().join("components");
        std::fs::create_dir_all(&link_dir).unwrap();
        let link = link_dir.join("snippet.css");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        for (name, register) in [("islands", true), ("SSR graph", false)] {
            let invalidation = published_deps(if register {
                Vec::new()
            } else {
                vec![link.clone()]
            });
            if register {
                invalidation.replace_islands([link.clone()]);
            }
            for edited in [&link, &real] {
                let plan = browser_refresh_tick_plan(
                    GranularityPolicy::default().with_raw_import_invalidation(invalidation.clone()),
                    vec![(edited.clone(), ChangeKind::Modified)],
                );
                assert!(refreshes(&plan), "{name}: {}", edited.display());
            }
        }
    }

    /// #5360 — without change kinds (the path-only `tick`) nothing changes.
    #[test]
    fn the_stylesheet_skip_needs_the_change_kind_5360() {
        let config = OrchestratorConfig::new("/proj", vec![])
            .with_policy(published().with_browser_graph_refresh());
        let orch = BuildOrchestrator::new(config, make_graph(), CountingPipeline::default());
        let plan = orch.plan_for_changes([PathBuf::from("/proj/styles/global.css")]);
        assert!(refreshes(&plan));
    }

    #[test]
    fn original_raw_target_edit_reruns_islands_and_client_scripts() {
        let invalidation = crate::policy::RawImportInvalidation::default();
        let target = PathBuf::from("/proj/data/noise.frag");
        invalidation.replace_islands([target.clone()]);
        invalidation.replace_client_scripts([target.clone()]);
        let config = OrchestratorConfig::new("/proj", vec![PathBuf::from("data")]).with_policy(
            crate::policy::GranularityPolicy::default()
                .with_raw_import_invalidation(invalidation.clone()),
        );
        let orch = BuildOrchestrator::new(config, make_graph(), CountingPipeline::default());

        // The importer is unchanged; only the terminal target is the watcher
        // event. Both consumer pipelines must rerun.
        let plan = orch.plan_for_changes([target.clone()]);
        assert!(plan.rerun_islands, "raw target must rerun islands");
        assert!(
            plan.rerun_client_scripts,
            "raw target must rerun client scripts"
        );

        // Successful graph replacement is also the stale-dependency hygiene
        // contract: an import removal must stop old targets triggering work.
        invalidation.replace_islands(Vec::new());
        invalidation.replace_client_scripts(Vec::new());
        let plan = orch.plan_for_changes([target]);
        assert!(!plan.rerun_islands);
        assert!(!plan.rerun_client_scripts);
    }

    #[test]
    fn client_raw_dependency_planning_survives_delete_recreate_and_replaces_stale_targets() {
        let invalidation = crate::policy::RawImportInvalidation::default();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("pages")).unwrap();
        std::fs::create_dir_all(root.join("lib")).unwrap();
        let payload = root.join("lib/client-payload.txt");
        let next_payload = root.join("lib/next-client-payload.txt");
        std::fs::write(&payload, "generation one\n").unwrap();
        invalidation.replace_client_scripts([payload.clone()]);
        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let config = OrchestratorConfig::new(&root, vec![PathBuf::from("pages")]).with_policy(
            crate::policy::GranularityPolicy::default()
                .with_raw_import_invalidation(invalidation.clone()),
        );
        let orch = BuildOrchestrator::new(config, make_graph(), pipeline);
        let dist = tempfile::tempdir().unwrap();

        orch.tick_with_kinds(
            vec![(payload.clone(), ChangeKind::Modified)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();
        let edited = applies.lock().unwrap().last().unwrap().clone();
        assert!(edited.rerun_client_scripts);
        assert!(
            !edited.rerun_islands,
            "client-owned raw targets must not cross-classify as islands dependencies"
        );

        std::fs::remove_file(&payload).unwrap();
        orch.tick_with_kinds(
            vec![(payload.clone(), ChangeKind::Removed)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();
        let deleted = applies.lock().unwrap().last().unwrap().clone();
        assert!(deleted.rerun_client_scripts);
        assert!(!deleted.rerun_islands);

        // The lexical alias remains live while the target is absent, so a
        // recreate can recover. The next successful bundle then atomically
        // replaces it with the newly-discovered target.
        std::fs::write(&payload, "generation two\n").unwrap();
        let recreated = orch.plan_for_changes([payload.clone()]);
        assert!(recreated.rerun_client_scripts);
        assert!(!recreated.rerun_islands);
        std::fs::write(&next_payload, "next generation\n").unwrap();
        invalidation.replace_client_scripts([next_payload.clone()]);
        let stale_tick = orch.plan_for_changes([payload]);
        assert!(
            !stale_tick.rerun_client_scripts,
            "successful client raw graph replacement must clear stale ownership"
        );
        let next_tick = orch.plan_for_changes([next_payload]);
        assert!(next_tick.rerun_client_scripts);
        assert!(!next_tick.rerun_islands);
    }

    #[test]
    fn client_script_worker_dependency_replacement_stops_stale_pipeline_planning() {
        let invalidation = crate::policy::RawImportInvalidation::default();
        let old_helper = PathBuf::from("/proj/lib/old-worker-helper.ts");
        let next_helper = PathBuf::from("/proj/lib/next-worker-helper.ts");
        invalidation.replace_client_script_workers([old_helper.clone()]);
        let config = OrchestratorConfig::new("/proj", vec![PathBuf::from("pages")]).with_policy(
            crate::policy::GranularityPolicy::default()
                .with_raw_import_invalidation(invalidation.clone()),
        );
        let orch = BuildOrchestrator::new(config, make_graph(), CountingPipeline::default());

        let first_tick = orch.plan_for_changes([old_helper.clone()]);
        assert!(
            first_tick.rerun_client_scripts,
            "worker dependency edits must re-emit the owning client script"
        );
        assert!(!first_tick.rerun_islands);

        invalidation.replace_client_script_workers([next_helper.clone()]);
        let stale_tick = orch.plan_for_changes([old_helper]);
        assert!(
            !stale_tick.rerun_client_scripts,
            "a removed worker edge must clear stale invalidation ownership"
        );
        assert!(orch.plan_for_changes([next_helper]).rerun_client_scripts);
    }

    /// Issue #1710: a workspace-sibling PLAIN module (neither a `?raw` target
    /// nor a worker dependency) must still trigger `mark_client_scripts()` —
    /// this is the orchestrator-side half of the bug fix, mirroring the
    /// worker-registry test above for the new `client_script_siblings` set.
    #[test]
    fn client_script_sibling_dependency_replacement_stops_stale_pipeline_planning() {
        let invalidation = crate::policy::RawImportInvalidation::default();
        let old_sibling = PathBuf::from("/workspace/lib/shared/plain.ts");
        let next_sibling = PathBuf::from("/workspace/lib/shared/next-plain.ts");
        invalidation.replace_client_script_siblings([old_sibling.clone()]);
        let config = OrchestratorConfig::new("/proj", vec![PathBuf::from("pages")]).with_policy(
            crate::policy::GranularityPolicy::default()
                .with_raw_import_invalidation(invalidation.clone()),
        );
        let orch = BuildOrchestrator::new(config, make_graph(), CountingPipeline::default());

        let first_tick = orch.plan_for_changes([old_sibling.clone()]);
        assert!(
            first_tick.rerun_client_scripts,
            "a sibling plain-module edit must re-emit the owning client script"
        );
        assert!(!first_tick.rerun_islands);

        invalidation.replace_client_script_siblings([next_sibling.clone()]);
        let stale_tick = orch.plan_for_changes([old_sibling]);
        assert!(
            !stale_tick.rerun_client_scripts,
            "a sibling that stopped being reachable must clear stale invalidation ownership"
        );
        assert!(orch.plan_for_changes([next_sibling]).rerun_client_scripts);
    }

    /// Issue #1711 (Sibling Invalidation epic #1709, confirm pass) — the
    /// DELETION gate. `tick_with_kinds` excludes removed paths from
    /// `plan_for_changes`'s classification (the cold-start All-fallback
    /// would be wrong for an intentional deletion) and instead applies the
    /// `is_client_script_*_target` checks directly against the removed path
    /// in its own loop. `is_client_script_sibling_target` was added to that
    /// loop alongside raw/worker in #1710; this proves the sibling registry
    /// is actually wired into the deletion path, not just the two edit-time
    /// gates already covered above. Mirrors
    /// `client_raw_dependency_planning_survives_delete_recreate_and_replaces_stale_targets`.
    #[test]
    fn client_script_sibling_dependency_deletion_reruns_client_scripts_and_clears_stale_ownership()
    {
        let invalidation = crate::policy::RawImportInvalidation::default();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("pages")).unwrap();
        std::fs::create_dir_all(root.join("lib/shared")).unwrap();
        let sibling = root.join("lib/shared/plain.ts");
        let next_sibling = root.join("lib/shared/next-plain.ts");
        std::fs::write(&sibling, "export const plain = 'ZFB_SIBLING';\n").unwrap();
        invalidation.replace_client_script_siblings([sibling.clone()]);
        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let config = OrchestratorConfig::new(&root, vec![PathBuf::from("pages")]).with_policy(
            crate::policy::GranularityPolicy::default()
                .with_raw_import_invalidation(invalidation.clone()),
        );
        let orch = BuildOrchestrator::new(config, make_graph(), pipeline);
        let dist = tempfile::tempdir().unwrap();

        orch.tick_with_kinds(
            vec![(sibling.clone(), ChangeKind::Modified)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();
        let edited = applies.lock().unwrap().last().unwrap().clone();
        assert!(edited.rerun_client_scripts);
        assert!(!edited.rerun_islands);

        std::fs::remove_file(&sibling).unwrap();
        orch.tick_with_kinds(
            vec![(sibling.clone(), ChangeKind::Removed)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();
        let deleted = applies.lock().unwrap().last().unwrap().clone();
        assert!(
            deleted.rerun_client_scripts,
            "deleting a sibling plain module must still rerun client scripts \
             so the owning bundle is re-emitted without the removed import"
        );
        assert!(!deleted.rerun_islands);

        // Stale-ownership hygiene: after a deletion the lexical alias stays
        // live (recreate can recover), but once a successful bundle replaces
        // the graph with a different target, the old path must stop owning
        // client-script reruns.
        invalidation.replace_client_script_siblings([next_sibling.clone()]);
        let stale_tick = orch.plan_for_changes([sibling]);
        assert!(
            !stale_tick.rerun_client_scripts,
            "successful sibling graph replacement must clear stale ownership after a deletion"
        );
        assert!(orch.plan_for_changes([next_sibling]).rerun_client_scripts);
    }

    // -----------------------------------------------------------------
    // Issue #1819 / epic #1995 — option (b): `PathClass::Content` reruns
    // the wind candidate discovery ONLY under a registered CSS mirror root.
    // -----------------------------------------------------------------

    /// Build a workspace-shaped fixture whose HOST project sits at
    /// `sub-packages/host` and whose claimed CSS sibling-mirror root is
    /// `lib/ushared`, with the mirror root already published into a fresh
    /// [`crate::policy::RawImportInvalidation`]. Returns the host project
    /// root, the mirror root, and the policy carrying the registry.
    fn css_mirror_root_fixture(ws: &std::path::Path) -> (PathBuf, PathBuf, GranularityPolicy) {
        let project = ws.join("sub-packages/host");
        std::fs::create_dir_all(project.join("pages")).unwrap();
        std::fs::create_dir_all(project.join("content")).unwrap();
        let mirror_root = ws.join("lib/ushared");
        std::fs::create_dir_all(&mirror_root).unwrap();

        let invalidation = crate::policy::RawImportInvalidation::default();
        invalidation.replace_css_mirror_roots([mirror_root.clone()]);
        let policy = GranularityPolicy::default().with_raw_import_invalidation(invalidation);
        (project, mirror_root, policy)
    }

    /// The infra dir names the `zfb` command layer threads down in dev
    /// (`CSS_SIBLING_MIRROR_SKIP_DIRS`, via
    /// `OrchestratorConfig::with_css_mirror_skip_dir_names`). Spelled here
    /// only to give these unit fixtures the production wiring — the gate
    /// itself never carries a list of its own.
    fn css_mirror_skip_dir_names() -> Vec<String> {
        [
            "node_modules",
            "dist",
            ".git",
            "target",
            ".turbo",
            ".next",
            ".vercel",
        ]
        .into_iter()
        .map(str::to_string)
        .collect()
    }

    fn orch_for_css_mirror_root<P: AssetPipeline>(
        pipeline: P,
        project: &std::path::Path,
        policy: GranularityPolicy,
    ) -> BuildOrchestrator<P> {
        BuildOrchestrator::new(
            OrchestratorConfig::new(
                project,
                vec![PathBuf::from("pages"), PathBuf::from("content")],
            )
            .with_policy(policy)
            .with_css_mirror_skip_dir_names(css_mirror_skip_dir_names()),
            make_graph(),
            pipeline,
        )
    }

    /// The positive case, plus the MANDATORY registry-population assertion.
    ///
    /// `l-lessons-dev-watcher-narrowing`: #1058 shipped a guard that was
    /// correct in shape and dead in practice for two releases because the
    /// registry it keyed on was never populated in the guarded scenario. So
    /// this test proves BOTH halves — `css_mirror_root_paths()` is non-empty
    /// AND the edited path actually resolves inside one of those roots.
    /// (The end-to-end half — that the real dev boot CSS pass publishes a
    /// root containing a sibling `.mdx` — is asserted in the `zfb` crate by
    /// `dev::tests::dev_boot_css_mirror_roots_cover_a_sibling_mdx_file`.)
    #[test]
    fn sibling_mirror_root_mdx_edit_reruns_css() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().canonicalize().unwrap();
        let (project, mirror_root, policy) = css_mirror_root_fixture(&ws);
        let sibling_mdx = mirror_root.join("notes.mdx");
        std::fs::write(&sibling_mdx, "# sibling notes\n").unwrap();

        let roots = policy.css_mirror_root_paths();
        assert!(
            !roots.is_empty(),
            "the mirror-root registry the gate is keyed on must be POPULATED in the \
             scenario it guards — an empty registry makes the gate dead code that \
             reads as coverage (see #1058 / l-lessons-dev-watcher-narrowing)"
        );
        assert!(
            policy.is_under_css_mirror_root(&sibling_mdx),
            "a populated registry that does not actually CONTAIN the edited path is the \
             same dead guard with extra steps: {roots:?} vs {}",
            sibling_mdx.display()
        );

        assert_eq!(
            classify_change_with_content_roots(
                &sibling_mdx,
                &project,
                &[PathBuf::from("pages"), PathBuf::from("content")],
                |_| false,
            ),
            PathClass::Content,
            "fixture sanity: the out-of-root .mdx must classify as Content, which is \
             exactly the class #1288's Module-only mark_css rule skipped"
        );

        let orch = orch_for_css_mirror_root(CountingPipeline::default(), &project, policy);
        let plan = orch.plan_for_changes([sibling_mdx]);

        assert!(
            plan.rerun_css,
            "a .mdx edit inside a claimed CSS mirror root must rerun the zudo-wind \
             content scan (#1819)"
        );
        // Page selection is deliberately UNTOUCHED by this epic: an unknown
        // content path must keep tripping the conservative All-fallback,
        // which is currently the only thing re-rendering aggregate pages
        // (issue #1583).
        assert!(
            plan.pages.is_all(),
            "this epic adds a CSS-rerun signal only — page selection must be unchanged"
        );
    }

    /// A declared package root keeps its own `dist` and `node_modules` live
    /// (the wind walk traverses them) while a mirror root keeps pruning them,
    /// and both roots are registered for the recursive watch.
    #[test]
    fn package_root_dist_edit_reruns_css_and_is_watched() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().canonicalize().unwrap();
        let (project, mirror_root, policy) = css_mirror_root_fixture(&ws);
        let package_root = ws.join("packages/ui");
        std::fs::create_dir_all(package_root.join("dist")).unwrap();
        std::fs::create_dir_all(mirror_root.join("dist")).unwrap();
        let package_dist = package_root.join("dist/notes.mdx");
        let mirror_dist = mirror_root.join("dist/notes.mdx");
        std::fs::write(&package_dist, "# package\n").unwrap();
        std::fs::write(&mirror_dist, "# mirror\n").unwrap();
        policy
            .raw_import_invalidation
            .replace_css_package_roots([package_root.clone()]);

        struct Recorder(Vec<(BTreeSet<PathBuf>, Vec<String>)>, BTreeSet<PathBuf>);
        impl DynamicWatchRegistrar for Recorder {
            fn watch_additional_files(&mut self, _paths: BTreeSet<PathBuf>) -> Vec<PathBuf> {
                Vec::new()
            }
            fn sync_recursive_dir_watches(
                &mut self,
                desired_roots: BTreeSet<PathBuf>,
                skip_dir_names: &[String],
            ) -> Vec<PathBuf> {
                self.0.push((desired_roots, skip_dir_names.to_vec()));
                Vec::new()
            }
            fn set_recursive_dir_traversals(&mut self, roots: BTreeSet<PathBuf>, names: &[&str]) {
                assert_eq!(names, PACKAGE_ROOT_TRAVERSED_DIR_NAMES);
                self.1 = roots;
            }
        }
        let mut recorder = Recorder(Vec::new(), BTreeSet::new());
        register_dynamic_dependency_watches(
            &mut recorder,
            &project,
            &policy,
            &css_mirror_skip_dir_names(),
        );
        assert_eq!(
            recorder.0[0].0,
            BTreeSet::from([mirror_root.clone(), package_root.clone()])
        );
        assert_eq!(recorder.1, BTreeSet::from([package_root.clone()]));

        let orch = orch_for_css_mirror_root(CountingPipeline::default(), &project, policy);
        assert!(
            orch.plan_for_changes([package_dist]).rerun_css,
            "an edit under a package root's dist must rerun the wind scan"
        );
        assert!(
            !orch.plan_for_changes([mirror_dist]).rerun_css,
            "a mirror root still prunes dist"
        );
    }

    /// Policy holding one `watchDirectories` declaration (issue #4894).
    fn policy_with_plugin_watch_directory(
        root: &Path,
        include: Option<&[&str]>,
        read_since: Option<std::time::SystemTime>,
    ) -> crate::policy::GranularityPolicy {
        let mut registry = crate::plugin_registries::VirtualModuleRegistry::new();
        registry.insert(crate::plugin_registries::VirtualModuleEntry {
            specifier: "virtual:posts".into(),
            plugin: "p".into(),
            loader_id: crate::plugin_registries::VirtualLoaderId("v0".into()),
            watch_files: Vec::new(),
            watch_directories: vec![crate::plugin_registries::WatchDirectory {
                path: root.to_path_buf(),
                include: include.map(|p| p.iter().map(|s| s.to_string()).collect()),
                exclude: Vec::new(),
            }],
        });
        let directories =
            crate::plugin_watch_dirs::PluginWatchDirectories::from_registry(&registry);
        let invalidation = crate::policy::RawImportInvalidation::default();
        match read_since {
            Some(since) => {
                invalidation.replace_plugin_watch_directories_read_since(directories, since)
            }
            None => invalidation.replace_plugin_watch_directories(directories),
        }
        crate::policy::GranularityPolicy::default().with_raw_import_invalidation(invalidation)
    }

    /// Issue #4894 — plugin roots are ADDED to the replace-semantics
    /// recursive set (CSS mirror and package roots survive), stay
    /// unfiltered by the CSS skip names, and get an exact parent watch.
    #[test]
    fn plugin_watch_directory_roots_join_recursive_set_without_dropping_css_roots() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().canonicalize().unwrap();
        let (project, mirror_root, _) = css_mirror_root_fixture(&ws);
        let plugin_root = ws.join("plugin-data");
        std::fs::create_dir_all(&plugin_root).unwrap();
        let package_root = ws.join("packages/ui");
        std::fs::create_dir_all(&package_root).unwrap();
        let policy = policy_with_plugin_watch_directory(&plugin_root, None, None);
        policy
            .raw_import_invalidation
            .replace_css_mirror_roots([mirror_root.clone()]);
        policy
            .raw_import_invalidation
            .replace_css_package_roots([package_root.clone()]);

        #[derive(Default)]
        struct Recorder {
            synced: Vec<BTreeSet<PathBuf>>,
            exact: Vec<BTreeSet<PathBuf>>,
            unfiltered: Vec<BTreeSet<PathBuf>>,
        }
        impl DynamicWatchRegistrar for Recorder {
            fn watch_additional_files(&mut self, _paths: BTreeSet<PathBuf>) -> Vec<PathBuf> {
                Vec::new()
            }
            fn sync_recursive_dir_watches(
                &mut self,
                desired_roots: BTreeSet<PathBuf>,
                _skip_dir_names: &[String],
            ) -> Vec<PathBuf> {
                self.synced.push(desired_roots);
                Vec::new()
            }
            fn watch_exact_files(&mut self, paths: BTreeSet<PathBuf>) -> Vec<PathBuf> {
                self.exact.push(paths);
                Vec::new()
            }
            fn set_recursive_dir_unfiltered_roots(&mut self, roots: BTreeSet<PathBuf>) {
                self.unfiltered.push(roots);
            }
        }
        let mut recorder = Recorder::default();
        register_dynamic_dependency_watches(
            &mut recorder,
            &project,
            &policy,
            &css_mirror_skip_dir_names(),
        );
        assert_eq!(
            recorder.synced[0],
            BTreeSet::from([mirror_root, package_root, plugin_root.clone()])
        );
        assert_eq!(recorder.exact[0], BTreeSet::from([plugin_root.clone()]));
        assert_eq!(recorder.unfiltered[0], BTreeSet::from([plugin_root]));
    }

    /// Issue #4894 — a matching file or a directory structure change gates
    /// the pre-tick refresh and invalidates every page; a non-matching
    /// file edit does neither.
    #[test]
    fn plugin_watch_directory_match_gates_refresh_and_invalidation() {
        let tmp = tempfile::tempdir().unwrap();
        // Canonical on both sides: on Windows `canonicalize` adds the `\\?\`
        // prefix, and a path outside the configured project root plans All.
        let project = tmp.path().canonicalize().unwrap();
        let root = project.join("posts");
        std::fs::create_dir_all(&root).unwrap();
        let policy = policy_with_plugin_watch_directory(&root, Some(&["**/*.md"]), None);
        let notes = root.join("notes.txt");
        std::fs::write(&notes, "x").unwrap();
        let new_dir = root.join("nested");
        std::fs::create_dir_all(&new_dir).unwrap();

        assert!(pre_tick_refresh_applies(
            &policy,
            &[(root.join("a.md"), ChangeKind::Created)]
        ));
        assert!(pre_tick_refresh_applies(
            &policy,
            &[(new_dir.clone(), ChangeKind::Created)]
        ));
        assert!(pre_tick_refresh_applies(
            &policy,
            &[(root.clone(), ChangeKind::Removed)]
        ));
        assert!(!pre_tick_refresh_applies(
            &policy,
            &[(notes.clone(), ChangeKind::Modified)]
        ));

        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new(&project, Vec::<PathBuf>::new()).with_policy(policy),
            make_graph(),
            CountingPipeline::default(),
        );
        let plan = orch.plan_for_changes([new_dir]);
        assert!(plan.pages.is_all());
        assert!(plan.ssr_reload_needed);
        assert!(!orch.plan_for_changes([notes]).pages.is_all());
    }

    /// Issue #4894 review — a project-wide root with no `include` must not
    /// refresh itself on zfb's own output writes or `.git` traffic, whichever
    /// of the written roots and the declarations is published first.
    #[test]
    fn plugin_watch_directory_root_ignores_zfb_outputs_and_git() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().canonicalize().unwrap().join("site");
        for dir in ["dist", ".zfb-build/dev-assets", ".git", "content"] {
            std::fs::create_dir_all(project.join(dir)).unwrap();
        }
        let written = [project.join("dist"), project.join(".zfb-build")];
        let check = |policy: &crate::policy::GranularityPolicy| {
            for own in [
                project.join("dist/index.html"),
                project.join(".zfb-build/dev-assets/islands.js"),
                project.join(".git/index"),
            ] {
                assert!(
                    !pre_tick_refresh_applies(policy, &[(own.clone(), ChangeKind::Modified)]),
                    "{own:?}"
                );
            }
            assert!(pre_tick_refresh_applies(
                policy,
                &[(project.join("content/a.md"), ChangeKind::Modified)]
            ));
        };

        // Declarations first, written roots second.
        let policy = policy_with_plugin_watch_directory(&project, None, None);
        policy
            .raw_import_invalidation
            .set_zfb_written_roots(written.clone());
        check(&policy);

        // Written roots first, declarations second.
        let invalidation = crate::policy::RawImportInvalidation::default();
        invalidation.set_zfb_written_roots(written);
        let directories = {
            let mut registry = crate::plugin_registries::VirtualModuleRegistry::new();
            registry.insert(crate::plugin_registries::VirtualModuleEntry {
                specifier: "virtual:all".into(),
                plugin: "p".into(),
                loader_id: crate::plugin_registries::VirtualLoaderId("v1".into()),
                watch_files: Vec::new(),
                watch_directories: vec![crate::plugin_registries::WatchDirectory {
                    path: project.clone(),
                    include: None,
                    exclude: Vec::new(),
                }],
            });
            crate::plugin_watch_dirs::PluginWatchDirectories::from_registry(&registry)
        };
        invalidation.replace_plugin_watch_directories(directories);
        let policy =
            crate::policy::GranularityPolicy::default().with_raw_import_invalidation(invalidation);
        check(&policy);
    }

    /// Issue #4894 — once a recreated root is re-armed, files written
    /// before the arm (after setup's read start) are reconciled, and each
    /// (file, mtime) only once.
    #[test]
    fn rearmed_plugin_watch_directory_root_reconciles_unobserved_edits() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap().join("posts");
        std::fs::create_dir_all(&root).unwrap();
        let since = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        let policy = policy_with_plugin_watch_directory(&root, Some(&["**/*.md"]), Some(since));
        std::fs::write(root.join("a.md"), "a").unwrap();
        std::fs::write(root.join("skip.txt"), "s").unwrap();

        let changes = unobserved_edits_under(&policy, std::slice::from_ref(&root));
        let paths: Vec<PathBuf> = changes.into_iter().map(|change| change.path).collect();
        assert_eq!(paths, vec![root.join("a.md")]);
        assert!(
            unobserved_edits_under(&policy, std::slice::from_ref(&root)).is_empty(),
            "an accounted (file, mtime) is not reported twice"
        );
        assert!(unobserved_edits_under(&policy, &[tmp.path().join("elsewhere")]).is_empty());
    }

    /// Issue #4894 re-review — a root declared inside `node_modules` is
    /// reconciled like any other (the docs say `node_modules` stays live).
    #[test]
    fn plugin_watch_directory_root_inside_node_modules_is_reconciled() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp
            .path()
            .canonicalize()
            .unwrap()
            .join("node_modules/data-pkg/entries");
        std::fs::create_dir_all(&root).unwrap();
        let since = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        let policy = policy_with_plugin_watch_directory(&root, None, Some(since));
        std::fs::write(root.join("a.json"), "{}").unwrap();
        let changes = unobserved_edits_under(&policy, std::slice::from_ref(&root));
        let paths: Vec<PathBuf> = changes.into_iter().map(|change| change.path).collect();
        assert_eq!(paths, vec![root.join("a.json")]);
        assert!(policy.is_plugin_watch_target(&root.join("a.json")));
    }

    /// The negative that distinguishes option (b) from the REJECTED option
    /// (a) (`Content` → `mark_css` unconditionally). An ordinary in-root
    /// markdown edit must NOT gain a zudo-wind rescan — that would be a real
    /// dev-loop cost on content-heavy sites.
    ///
    /// The registry is non-empty here on purpose: the gate must discriminate
    /// by LOCATION, not merely be switched off.
    #[test]
    fn in_root_content_edit_outside_mirror_roots_does_not_rerun_css() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().canonicalize().unwrap();
        let (project, _mirror_root, policy) = css_mirror_root_fixture(&ws);
        let in_root_mdx = project.join("content/post.mdx");
        std::fs::write(&in_root_mdx, "# ordinary post\n").unwrap();

        assert!(
            !policy.css_mirror_root_paths().is_empty(),
            "the registry must be populated, or this negative proves nothing"
        );
        assert!(!policy.is_under_css_mirror_root(&in_root_mdx));

        let orch = orch_for_css_mirror_root(CountingPipeline::default(), &project, policy);
        let plan = orch.plan_for_changes([in_root_mdx]);

        assert!(
            !plan.rerun_css,
            "an ordinary in-root markdown edit must NOT rerun the zudo-wind content \
             scan — that is the whole reason option (b) was chosen over the \
             unconditional option (a)"
        );
    }

    /// The gate's NON-DEGENERACY, asserted directly.
    ///
    /// `is_under_css_mirror_root` is a subtree test, so a root that CONTAINS
    /// `project_root` matches every path in the project — silently turning
    /// option (b) into the rejected option (a) (every ordinary markdown edit
    /// reruns the wind candidate discovery) with no other test failing. Today the
    /// registry cannot hold such a root, because `resolve_mirror_root`
    /// rejects project-containing claims
    /// (`bundler::tests::resolve_mirror_root_never_returns_an_ancestor_of_project_root`);
    /// this pins the gate's own defensive re-check so a future claim-policy
    /// change cannot quietly widen it.
    #[test]
    fn degenerate_project_containing_mirror_root_does_not_rerun_css() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().canonicalize().unwrap();
        let (project, _mirror_root, _policy) = css_mirror_root_fixture(&ws);
        let in_root_mdx = project.join("content/post.mdx");
        std::fs::write(&in_root_mdx, "# ordinary post\n").unwrap();

        // Publish a root that swallows the project — the exact shape
        // `resolve_mirror_root` refuses to produce.
        let invalidation = crate::policy::RawImportInvalidation::default();
        invalidation.replace_css_mirror_roots([ws.join("sub-packages")]);
        let policy = GranularityPolicy::default().with_raw_import_invalidation(invalidation);
        assert!(
            policy.is_under_css_mirror_root(&in_root_mdx),
            "fixture sanity: the bare subtree test DOES match here — that is \
             precisely why the gate needs its own guard"
        );

        let orch = orch_for_css_mirror_root(CountingPipeline::default(), &project, policy);
        assert!(
            !orch.plan_for_changes([in_root_mdx]).rerun_css,
            "a mirror root containing the project must not make every in-root \
             markdown edit rerun the wind candidate discovery — that is option (a), which \
             this epic rejected"
        );
    }

    /// The gate must apply the SAME infra-dir exclusions wind source discovery
    /// applies (`CSS_SIBLING_MIRROR_SKIP_DIRS`, threaded down as
    /// `OrchestratorConfig::css_mirror_skip_dir_names`). A build artifact
    /// under a sibling's `dist/` cannot change the emitted CSS — the
    /// exclusion globs guarantee wind source discovery never includes it — so rerunning the
    /// scan for it is pure cost, and a gate that disagreed with the scan
    /// would be a second, drifting definition of "inside a claimed mirror
    /// region".
    #[test]
    fn mirror_root_infra_dir_event_does_not_rerun_css() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().canonicalize().unwrap();
        let (project, mirror_root, policy) = css_mirror_root_fixture(&ws);

        let generated = mirror_root.join("dist/generated.mdx");
        std::fs::create_dir_all(generated.parent().unwrap()).unwrap();
        std::fs::write(&generated, "# generated\n").unwrap();
        let nested = mirror_root.join("pkg/node_modules/dep/readme.md");
        std::fs::create_dir_all(nested.parent().unwrap()).unwrap();
        std::fs::write(&nested, "# vendored\n").unwrap();
        let source = mirror_root.join("docs/notes.mdx");
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        std::fs::write(&source, "# real source\n").unwrap();

        let orch = orch_for_css_mirror_root(CountingPipeline::default(), &project, policy);

        assert!(
            !orch.plan_for_changes([generated]).rerun_css,
            "a file under a mirror root's `dist/` is excluded from the wind source \
             scan, so it can never change the emitted CSS"
        );
        assert!(
            !orch.plan_for_changes([nested]).rerun_css,
            "the skip-dir filter must apply at ANY depth, not just directly \
             under the mirror root"
        );
        assert!(
            orch.plan_for_changes([source]).rerun_css,
            "a genuine source file elsewhere under the same root must still \
             rerun the scan — the filter must not break sibling scanning \
             wholesale"
        );
    }

    /// The removed-path fold: deleting a mirror-root markdown file changes
    /// the wind candidate set too (its classes must stop being emitted),
    /// so the fold applies the same rule as the live arm.
    #[test]
    fn sibling_mirror_root_mdx_removal_reruns_css() {
        use zfb_watcher::ChangeKind;
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().canonicalize().unwrap();
        let (project, mirror_root, policy) = css_mirror_root_fixture(&ws);
        let sibling_mdx = mirror_root.join("notes.mdx");
        std::fs::write(&sibling_mdx, "# sibling notes\n").unwrap();

        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let orch = orch_for_css_mirror_root(pipeline, &project, policy);
        let dist = tempfile::tempdir().unwrap();

        std::fs::remove_file(&sibling_mdx).unwrap();
        orch.tick_with_kinds(
            vec![(sibling_mdx, ChangeKind::Removed)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();

        let plan = applies.lock().unwrap().last().unwrap().clone();
        assert!(
            plan.rerun_css,
            "deleting a mirror-root .mdx must rerun the content scan so the classes it \
             was the sole source of stop being emitted"
        );
    }

    /// Issue #2077: the gap `sibling_mirror_root_mdx_removal_reruns_css`
    /// left open. Deleting a mirror-root `PathClass::Module` (`.tsx`) file
    /// leaves its utility classes in the served stylesheet until restart,
    /// because the pre-#2077 removed-path fold only ever consulted
    /// `content_under_css_mirror_root`, whose class gate never accepts
    /// `Module`. This is the RED-before / GREEN-after test for the fix —
    /// see the PR body for the recorded RED→GREEN transcript.
    #[test]
    fn sibling_mirror_root_module_removal_reruns_css() {
        use zfb_watcher::ChangeKind;
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().canonicalize().unwrap();
        let (project, mirror_root, policy) = css_mirror_root_fixture(&ws);
        let sibling_tsx = mirror_root.join("Widget.tsx");
        std::fs::write(&sibling_tsx, "export const Widget = () => null;\n").unwrap();

        assert_eq!(
            classify_change_with_content_roots(
                &sibling_tsx,
                &project,
                &[PathBuf::from("pages"), PathBuf::from("content")],
                |_| false,
            ),
            PathClass::Module,
            "fixture sanity: an out-of-root .tsx must classify as Module — exactly the \
             class `content_under_css_mirror_root`'s class gate always rejected"
        );

        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let orch = orch_for_css_mirror_root(pipeline, &project, policy);
        let dist = tempfile::tempdir().unwrap();

        std::fs::remove_file(&sibling_tsx).unwrap();
        orch.tick_with_kinds(
            vec![(sibling_tsx, ChangeKind::Removed)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();

        let plan = applies.lock().unwrap().last().unwrap().clone();
        assert!(
            plan.rerun_css,
            "deleting a mirror-root .tsx must rerun the content scan so the utility \
             classes it was the sole source of stop being emitted (#2077)"
        );
    }

    /// #3316 closes the in-root removal gap left outside #2077: a deleted
    /// source must deliver its removal hint to the CSS consumer immediately.
    #[test]
    fn in_root_module_removal_reruns_css() {
        use zfb_watcher::ChangeKind;
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().canonicalize().unwrap();
        let (project, _mirror_root, policy) = css_mirror_root_fixture(&ws);
        std::fs::create_dir_all(project.join("components")).unwrap();
        let in_root_tsx = project.join("components/Widget.tsx");
        std::fs::write(&in_root_tsx, "export const Widget = () => null;\n").unwrap();

        assert_eq!(
            classify_change_with_content_roots(
                &in_root_tsx,
                &project,
                &[PathBuf::from("pages"), PathBuf::from("content")],
                |_| false,
            ),
            PathClass::Module,
            "fixture sanity: an in-root .tsx under components/ must classify as Module"
        );
        assert!(
            !policy.is_under_css_mirror_root(&in_root_tsx),
            "fixture sanity: the in-root path must not itself be under the registered \
             mirror root, or this test does not isolate in-root invalidation"
        );

        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let orch = orch_for_css_mirror_root(pipeline, &project, policy);
        let dist = tempfile::tempdir().unwrap();

        std::fs::remove_file(&in_root_tsx).unwrap();
        orch.tick_with_kinds(
            vec![(in_root_tsx, ChangeKind::Removed)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();

        let plan = applies.lock().unwrap().last().unwrap().clone();
        assert!(
            plan.rerun_css,
            "an in-root Module deletion must retract its CSS candidates on this tick"
        );
    }

    /// Negative paired with the RED test above: a removal under a mirror
    /// root's `dist/` (a `css_mirror_skip_dir_names` infra dir) must NOT
    /// rerun the wind candidate discovery, matching the live-edit arm's own
    /// `mirror_root_infra_dir_event_does_not_rerun_css` — the skip-dir
    /// exclusion must hold for the removed-path fold too, even though the
    /// fold now consults the class-agnostic check unconditionally.
    #[test]
    fn mirror_root_infra_dir_module_removal_does_not_rerun_css() {
        use zfb_watcher::ChangeKind;
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().canonicalize().unwrap();
        let (project, mirror_root, policy) = css_mirror_root_fixture(&ws);
        let generated_tsx = mirror_root.join("dist/Generated.tsx");
        std::fs::create_dir_all(generated_tsx.parent().unwrap()).unwrap();
        std::fs::write(&generated_tsx, "export const Generated = () => null;\n").unwrap();

        assert_eq!(
            classify_change_with_content_roots(
                &generated_tsx,
                &project,
                &[PathBuf::from("pages"), PathBuf::from("content")],
                |_| false,
            ),
            PathClass::Module,
            "fixture sanity: an out-of-root .tsx must classify as Module, so this \
             negative genuinely exercises the skip-dir exclusion against the SAME \
             class the RED test above proves the fold now covers"
        );
        assert!(
            policy.is_under_css_mirror_root(&generated_tsx),
            "fixture sanity: the path must be under the registered mirror root as a \
             bare subtree match, or this negative proves nothing about the skip-dir \
             exclusion specifically"
        );

        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let orch = orch_for_css_mirror_root(pipeline, &project, policy);
        let dist = tempfile::tempdir().unwrap();

        std::fs::remove_file(&generated_tsx).unwrap();
        orch.tick_with_kinds(
            vec![(generated_tsx, ChangeKind::Removed)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();

        let plan = applies.lock().unwrap().last().unwrap().clone();
        assert!(
            !plan.rerun_css,
            "a removal under a mirror root's dist/ is excluded from the wind source discovery, \
             so it can never change the emitted CSS"
        );
    }

    /// `PathClass::Data`: an out-of-root `.json`/`.yaml` inside a mirror
    /// root takes the same conservative CSS-invalidation path as `Content`
    /// and `External`. The wind source allowlist still decides which files
    /// contribute candidates. Raised by review of the first #1997 pass,
    /// which covered only `Content` and `External`.
    #[test]
    fn sibling_mirror_root_data_file_reruns_css() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().canonicalize().unwrap();
        let (project, mirror_root, policy) = css_mirror_root_fixture(&ws);
        let data = mirror_root.join("tokens.json");
        std::fs::write(&data, "{\"cls\":\"bg-[#1a2b3c]\"}\n").unwrap();

        assert_eq!(
            classify_change_with_content_roots(
                &data,
                &project,
                &[PathBuf::from("pages"), PathBuf::from("content")],
                |_| false,
            ),
            PathClass::Data,
            "fixture sanity: an out-of-root .json classifies Data"
        );

        let orch = orch_for_css_mirror_root(CountingPipeline::default(), &project, policy);
        assert!(orch.plan_for_changes([data]).rerun_css);

        // Discrimination: an in-root data file is untouched.
        let tmp2 = tempfile::tempdir().unwrap();
        let ws2 = tmp2.path().canonicalize().unwrap();
        let (project2, _mirror2, policy2) = css_mirror_root_fixture(&ws2);
        let in_root_data = project2.join("content/tokens.json");
        std::fs::write(&in_root_data, "{}\n").unwrap();
        let orch2 = orch_for_css_mirror_root(CountingPipeline::default(), &project2, policy2);
        assert!(!orch2.plan_for_changes([in_root_data]).rerun_css);
    }

    /// The `External` arm: a mirror root can hold files whose extension is
    /// not on the classifier's whitelist (an out-of-root `.vue` classifies
    /// `External`). The wind source allowlist may exclude that extension, but
    /// the mirror-root invalidation policy still applies. The live `External`
    /// arm's `PageSelection::All` does not imply a CSS rescan, so the flag is
    /// set explicitly.
    #[test]
    fn sibling_mirror_root_external_file_reruns_css() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().canonicalize().unwrap();
        let (project, mirror_root, policy) = css_mirror_root_fixture(&ws);
        let external = mirror_root.join("widget.vue");
        std::fs::write(&external, "<template />\n").unwrap();

        assert_eq!(
            classify_change_with_content_roots(
                &external,
                &project,
                &[PathBuf::from("pages"), PathBuf::from("content")],
                |_| false,
            ),
            PathClass::External,
            "fixture sanity: a non-whitelisted out-of-root extension classifies External"
        );

        let orch = orch_for_css_mirror_root(CountingPipeline::default(), &project, policy);
        assert!(orch.plan_for_changes([external]).rerun_css);

        // Discrimination: the same extension OUTSIDE any mirror root stays
        // CSS-inert.
        let tmp2 = tempfile::tempdir().unwrap();
        let ws2 = tmp2.path().canonicalize().unwrap();
        let (project2, _mirror2, policy2) = css_mirror_root_fixture(&ws2);
        let unrelated = ws2.join("elsewhere/widget.vue");
        std::fs::create_dir_all(unrelated.parent().unwrap()).unwrap();
        std::fs::write(&unrelated, "<template />\n").unwrap();
        let orch2 = orch_for_css_mirror_root(CountingPipeline::default(), &project2, policy2);
        assert!(!orch2.plan_for_changes([unrelated]).rerun_css);
    }

    /// The hook-interception arm (`external_overrides`): a narrowing hook
    /// overrides the page SELECTION only, never the asset-rebuild flags —
    /// the same reasoning #1804 applied to `Module`.
    #[test]
    fn hook_narrowed_mirror_root_mdx_still_reruns_css() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().canonicalize().unwrap();
        let (project, mirror_root, policy) = css_mirror_root_fixture(&ws);
        let sibling_mdx = mirror_root.join("notes.mdx");
        std::fs::write(&sibling_mdx, "# sibling notes\n").unwrap();

        let hook: ExternalInvalidationHook =
            Arc::new(|_path: &Path| Some(vec![pid("/proj/pages/a.tsx")]));
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new(
                &project,
                vec![PathBuf::from("pages"), PathBuf::from("content")],
            )
            .with_policy(policy)
            .with_external_invalidation(hook),
            make_graph(),
            CountingPipeline::default(),
        );

        let plan = orch.plan_for_changes([sibling_mdx]);
        assert!(
            plan.rerun_css,
            "a hook may narrow the page set, but the mirror-root CSS rescan is not \
             the hook's to drop"
        );
        assert!(!plan.pages.is_all(), "fixture sanity: the hook did narrow");
    }

    /// Issue #1711 (Sibling Invalidation epic #1709, confirm pass) — the
    /// EXTERNAL-INVALIDATION gate. When an `external_invalidation` hook
    /// narrows an out-of-root path to a specific page set (issue #1038),
    /// `plan_for_changes` re-applies the asset-flag side effects (CSS /
    /// islands / client-scripts) additively rather than letting the hook's
    /// narrowing suppress them — `is_client_script_sibling_target` was added
    /// to that additive re-apply in #1710 alongside raw/worker. Mirrors
    /// `external_hook_narrowing_css_still_reruns_css` /
    /// `external_hook_narrowing_islands_module_still_reruns_islands`.
    #[test]
    fn external_hook_narrowing_client_script_sibling_still_reruns_client_scripts() {
        let sibling = PathBuf::from("/srv/shared/lib/plain.ts");
        let invalidation = crate::policy::RawImportInvalidation::default();
        invalidation.replace_client_script_siblings([sibling.clone()]);
        let hook: ExternalInvalidationHook =
            Arc::new(|_path: &Path| Some(vec![pid("/proj/pages/a.tsx")]));
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new(
                "/proj",
                vec![PathBuf::from("pages"), PathBuf::from("content")],
            )
            .with_policy(
                crate::policy::GranularityPolicy::default()
                    .with_raw_import_invalidation(invalidation),
            )
            .with_external_invalidation(hook),
            make_graph(),
            CountingPipeline::default(),
        );

        let plan = orch.plan_for_changes(vec![sibling]);
        match &plan.pages {
            PageSelection::Specific(s) => {
                assert_eq!(*s, BTreeSet::from([pid("/proj/pages/a.tsx")]));
            }
            other => unreachable!("expected PageSelection::Specific, got {other:?}"),
        }
        assert!(
            plan.rerun_client_scripts,
            "narrowing an external sibling plain-module path must still rerun client scripts"
        );
        assert!(!plan.rerun_islands);
        assert!(plan.ssr_reload_needed);
    }

    /// Condition-keyed replacement for a fixed `sleep(100ms)` + blind-drain
    /// pre-wait (issue #1835): proves a dynamically-registered watch over
    /// `sentinel_dir` is genuinely live by writing fresh-named sentinel
    /// files into it until one is observed on `rx`, draining every change
    /// seen along the way (including boot-time notify noise) so the
    /// caller's subsequent doubted write lands on a settled channel.
    ///
    /// `signal_seen` only counts a change as proof-of-life when its path is
    /// one of THIS call's own freshly-written sentinels (tracked in
    /// `written`) — a `starts_with(sentinel_dir)` predicate could be
    /// satisfied by unrelated queued traffic and would not be
    /// condition-keyed to this specific attempt.
    ///
    /// Mirrors `zfb-watcher/tests/recursive_dirs.rs`'s `sentinel_round_trip`;
    /// that helper can't be reused directly because `zfb-test-utils` (which
    /// owns the underlying `watcher_live_handshake` primitive) must not
    /// depend on `zfb-watcher` — see that crate's module docs — so this
    /// crate keeps its own thin wrapper.
    async fn settle_watch_with_sentinels(
        rx: &mut tokio::sync::mpsc::Receiver<Change>,
        sentinel_dir: &Path,
        label: &str,
    ) {
        let written: std::rc::Rc<std::cell::RefCell<Vec<PathBuf>>> =
            std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let written_writer = std::rc::Rc::clone(&written);
        let dir = sentinel_dir.to_path_buf();
        let lbl = label.to_string();

        let res = zfb_test_utils::watcher_live_handshake(
            zfb_test_utils::HandshakeOpts::new(Duration::from_secs(10)),
            move |idx| {
                let path = dir.join(format!("sentinel-{lbl}-{idx}.txt"));
                std::fs::write(&path, b"sentinel").expect("write sentinel file");
                written_writer.borrow_mut().push(path);
            },
            move || loop {
                match rx.try_recv() {
                    Ok(change) => {
                        if written.borrow().contains(&change.path) {
                            return true;
                        }
                    }
                    Err(_) => return false,
                }
            },
        )
        .await;

        assert!(
            res.live,
            "sentinel handshake under {sentinel_dir:?} ({label}) never observed one of its \
             own sentinels within {:?} ({} markers written) — the watch never came up live",
            res.elapsed, res.markers_written,
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn client_worker_dependency_outside_boot_roots_is_watched() {
        use std::time::Duration;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("pages")).unwrap();
        std::fs::create_dir_all(root.join("lib")).unwrap();
        let helper = root.join("lib/client-worker-helper.ts");
        std::fs::write(&helper, "export const marker = 'one';\n").unwrap();

        let invalidation = crate::policy::RawImportInvalidation::default();
        invalidation.replace_client_script_workers([helper.clone()]);
        let policy =
            crate::policy::GranularityPolicy::default().with_raw_import_invalidation(invalidation);
        assert!(policy.dynamic_dependency_paths().contains(&helper));
        assert!(policy.is_client_script_worker_target(&helper));
        assert!(!policy.is_islands_dependency(&helper));

        let (mut watcher, mut rx) = Watcher::start_with_debounce(
            &root,
            std::iter::once("pages"),
            Duration::from_millis(50),
        )
        .unwrap();
        register_dynamic_dependency_watches(&mut watcher, &root, &policy, &[]);

        // `lib/` is deliberately absent from the recursive boot roots. The
        // client worker registry must add its parent as a dynamic watch.
        // Prove that watch is genuinely live with a sentinel handshake
        // instead of a fixed settle sleep (see `settle_watch_with_sentinels`).
        settle_watch_with_sentinels(&mut rx, helper.parent().unwrap(), "client-worker").await;
        std::fs::write(&helper, "export const marker = 'two';\n").unwrap();
        let observed = tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(change) = rx.recv().await {
                if change.path == helper {
                    return Some(change.kind);
                }
            }
            None
        })
        .await
        .expect("outside-root client worker edit must reach the watcher");
        watcher.shutdown().await;
        assert!(
            matches!(observed, Some(ChangeKind::Created | ChangeKind::Modified)),
            "outside-root client worker edit must produce a write event, got {observed:?}"
        );
    }

    /// Issue #3176 item 8 — the CSS sibling-mirror recursive channel is
    /// reconciled with `dist` in its skip names, so a declared sibling
    /// `dist/` is NOT watched through it. A `dist/` file the SSR bundle
    /// actually imports still reaches the non-recursive dependency-parent
    /// channel, and `zfb_watcher`'s delivery filter exempts a dependency
    /// parent and its direct children from skip-dir suppression
    /// (`filter_exempts_boot_roots_and_dependency_dirs`).
    #[test]
    fn declared_sibling_dist_dependency_uses_the_parent_watch_channel() {
        #[derive(Default)]
        struct Recorder {
            files: BTreeSet<PathBuf>,
            exact: BTreeSet<PathBuf>,
            dirs: BTreeSet<PathBuf>,
            skips: Vec<String>,
        }
        impl DynamicWatchRegistrar for Recorder {
            fn watch_additional_files(&mut self, paths: BTreeSet<PathBuf>) -> Vec<PathBuf> {
                self.files.extend(paths);
                Vec::new()
            }
            fn watch_exact_files(&mut self, paths: BTreeSet<PathBuf>) -> Vec<PathBuf> {
                self.exact.extend(paths);
                Vec::new()
            }
            fn sync_recursive_dir_watches(
                &mut self,
                desired_roots: BTreeSet<PathBuf>,
                skip_dir_names: &[String],
            ) -> Vec<PathBuf> {
                self.dirs.extend(desired_roots);
                self.skips = skip_dir_names.to_vec();
                Vec::new()
            }
        }

        let sibling = PathBuf::from("/ws/packages/lib");
        let dist_dep = sibling.join("dist/index.js");
        let invalidation = crate::policy::RawImportInvalidation::default();
        invalidation.replace_css_mirror_roots([sibling.clone()]);
        let project = Path::new("/ws/site");
        let map = project.join("mdx-components.tsx");
        let helper = project.join("Label.ts");
        invalidation.replace_ssr_module_deps([dist_dep.clone(), map.clone(), helper.clone()]);
        let policy =
            crate::policy::GranularityPolicy::default().with_raw_import_invalidation(invalidation);
        let skips = vec!["node_modules".to_string(), "dist".to_string()];

        let mut recorder = Recorder::default();
        register_dynamic_dependency_watches(&mut recorder, project, &policy, &skips);
        assert_eq!(recorder.exact, BTreeSet::from([map, helper]));
        assert!(!recorder.files.iter().any(|p| p.parent() == Some(project)));

        assert!(recorder.dirs.contains(&sibling));
        assert!(
            recorder.skips.iter().any(|name| name == "dist"),
            "the recursive CSS channel still skips dist: {:?}",
            recorder.skips
        );
        assert!(
            recorder.files.contains(&dist_dep),
            "the imported dist file must be offered to the parent-watch channel: {:?}",
            recorder.files
        );
    }

    /// A dependency in the project root or a folder above it (a tsconfig or
    /// jsconfig candidate) gets an exact-file watch: a broad parent watch
    /// there admitted dev's own log in the project and zfb's temp files in
    /// the temp folder, each starting another rebuild without end.
    #[test]
    fn root_and_ancestor_dependencies_use_exact_file_watches() {
        #[derive(Default)]
        struct Recorder {
            files: BTreeSet<PathBuf>,
            exact: BTreeSet<PathBuf>,
        }
        impl DynamicWatchRegistrar for Recorder {
            fn watch_additional_files(&mut self, paths: BTreeSet<PathBuf>) -> Vec<PathBuf> {
                self.files.extend(paths);
                Vec::new()
            }
            fn watch_exact_files(&mut self, paths: BTreeSet<PathBuf>) -> Vec<PathBuf> {
                self.exact.extend(paths);
                Vec::new()
            }
            fn sync_recursive_dir_watches(
                &mut self,
                _desired_roots: BTreeSet<PathBuf>,
                _skip_dir_names: &[String],
            ) -> Vec<PathBuf> {
                Vec::new()
            }
        }

        let project = Path::new("/tmp/x/site");
        let candidates = [
            project.join("tsconfig.json"),
            PathBuf::from("/tmp/x/tsconfig.json"),
            PathBuf::from("/tmp/jsconfig.json"),
            PathBuf::from("/tsconfig.json"),
        ];
        let sibling = PathBuf::from("/tmp/x/lib/src/worker.ts");
        let inside = project.join("components/card.tsx");
        let invalidation = crate::policy::RawImportInvalidation::default();
        invalidation.replace_islands(
            candidates
                .iter()
                .cloned()
                .chain([sibling.clone(), inside.clone()]),
        );
        let policy =
            crate::policy::GranularityPolicy::default().with_raw_import_invalidation(invalidation);

        let mut recorder = Recorder::default();
        register_dynamic_dependency_watches(&mut recorder, project, &policy, &[]);
        assert_eq!(recorder.exact, BTreeSet::from(candidates.clone()));
        for candidate in &candidates {
            assert!(!recorder.files.contains(candidate), "{candidate:?}");
        }
        assert!(recorder.files.contains(&sibling), "{:?}", recorder.files);
        assert!(recorder.files.contains(&inside), "{:?}", recorder.files);
    }

    #[tokio::test]
    async fn newly_admitted_root_helper_reconciles_an_edit_before_registration() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let config = OrchestratorConfig::new(&root, vec![]);
        let (mut watcher, _rx) = Watcher::start_with_options(
            &root,
            std::iter::empty::<&str>(),
            std::iter::empty::<&Path>(),
            watch_options_for(&config),
        )
        .unwrap();
        let helper = root.join("Label.ts");
        let since = std::time::SystemTime::now() - Duration::from_secs(60);
        std::fs::write(&helper, "export const label = 'edited';").unwrap();
        config
            .policy
            .raw_import_invalidation
            .replace_ssr_module_deps_read_since(
                [root.join("mdx-components.tsx"), helper.clone()],
                since,
            );
        let registered =
            register_dynamic_dependency_watches(&mut watcher, &root, &config.policy, &[]);
        assert_eq!(registered, vec![helper.clone()]);
        let changes = unobserved_edits_under(&config.policy, &registered);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].path, helper);
        assert!(
            register_dynamic_dependency_watches(&mut watcher, &root, &config.policy, &[])
                .is_empty()
        );
        watcher.shutdown().await;
    }

    /// Issue #3162 — an SSR module dependency under an in-root directory that
    /// is NOT a recursive watch root (`packages/data/`, the root-site repro)
    /// must get a dynamic parent watch from the SSR registry alone, and an
    /// edit of it must reach the watcher. No other channel claims
    /// `packages/data/` here, so this proves the SSR set specifically.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ssr_module_dependency_outside_boot_roots_is_watched() {
        use std::time::Duration;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("pages")).unwrap();
        std::fs::create_dir_all(root.join("packages/data")).unwrap();
        let dep = root.join("packages/data/value.json");
        std::fs::write(&dep, r#"{"label":"one"}"#).unwrap();

        let invalidation = crate::policy::RawImportInvalidation::default();
        invalidation.replace_ssr_module_deps([dep.clone()]);
        let policy =
            crate::policy::GranularityPolicy::default().with_raw_import_invalidation(invalidation);
        assert!(policy.dynamic_dependency_paths().contains(&dep));
        assert!(policy.is_ssr_module_dependency(&dep));
        assert!(!policy.is_islands_dependency(&dep));
        assert!(!policy.is_client_script_worker_target(&dep));

        let (mut watcher, mut rx) = Watcher::start_with_debounce(
            &root,
            std::iter::once("pages"),
            Duration::from_millis(50),
        )
        .unwrap();
        let newly_watched = register_dynamic_dependency_watches(&mut watcher, &root, &policy, &[]);
        assert!(
            newly_watched.contains(&root.join("packages/data")),
            "the SSR dependency's parent must be newly watched, got {newly_watched:?}"
        );

        settle_watch_with_sentinels(&mut rx, dep.parent().unwrap(), "ssr-module-dep").await;
        std::fs::write(&dep, r#"{"label":"two"}"#).unwrap();
        let observed = tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(change) = rx.recv().await {
                if change.path == dep {
                    return Some(change.kind);
                }
            }
            None
        })
        .await
        .expect("SSR module dependency edit must reach the watcher");
        watcher.shutdown().await;
        assert!(
            matches!(observed, Some(ChangeKind::Created | ChangeKind::Modified)),
            "SSR module dependency edit must produce a write event, got {observed:?}"
        );
    }

    /// Issue #3162 — a registered SSR dependency that classifies
    /// `Unclassified` (or `Asset`) must still reload the SSR host, on edit
    /// and on removal; the unregistered control stays a no-op.
    #[test]
    fn ssr_module_dependency_marks_ssr_reload_whatever_its_class() {
        use zfb_watcher::ChangeKind;
        let unclassified = PathBuf::from("/proj/packages/shared/notes.txt");
        let asset = PathBuf::from("/proj/packages/ui/public/strings.json");
        let unregistered = PathBuf::from("/proj/packages/shared/other.txt");
        let invalidation = crate::policy::RawImportInvalidation::default();
        invalidation.replace_ssr_module_deps([unclassified.clone(), asset.clone()]);
        let mut graph = DependencyGraph::new();
        graph.upsert(PageDeps::new(
            pid("/proj/pages/a.tsx"),
            vec![(asset.clone(), DepKind::Module)],
        ));
        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new("/proj", vec![PathBuf::from("pages")]).with_policy(
                crate::policy::GranularityPolicy::default()
                    .with_raw_import_invalidation(invalidation),
            ),
            Arc::new(Mutex::new(graph)),
            pipeline,
        );

        let project = Path::new("/proj");
        assert_eq!(
            classify_change_with_content_roots(&unclassified, project, &[], |_| false),
            PathClass::Unclassified
        );
        assert_eq!(
            classify_change_with_content_roots(&asset, project, &[], |_| false),
            PathClass::Asset
        );

        let plan = orch.plan_for_changes(vec![unclassified.clone()]);
        assert!(plan.ssr_reload_needed, "Unclassified SSR dep edit");
        let plan = orch.plan_for_changes(vec![asset.clone()]);
        assert!(plan.ssr_reload_needed, "Asset SSR dep edit");
        assert_eq!(
            plan.pages,
            PageSelection::Specific(BTreeSet::from([pid("/proj/pages/a.tsx")])),
            "the Asset arm selects no pages itself; the dep's Module consumers are merged in"
        );
        let plan = orch.plan_for_changes(vec![unregistered.clone()]);
        assert!(
            plan.is_noop(),
            "control: an unregistered Unclassified path stays a no-op"
        );

        let dist = tempfile::tempdir().unwrap();
        orch.tick_with_kinds(
            vec![(unclassified.clone(), ChangeKind::Removed)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();
        let plans = applies.lock().unwrap();
        assert_eq!(plans.len(), 1, "a removed SSR dep must not be a no-op tick");
        assert!(plans[0].ssr_reload_needed, "removed SSR dep");
    }

    /// Records every file set offered to the parent-watch channel, in call
    /// order, for the boot-ordering tests below.
    #[derive(Clone, Default)]
    struct RecordingRegistrar {
        offered: Arc<Mutex<Vec<BTreeSet<PathBuf>>>>,
    }
    impl DynamicWatchRegistrar for RecordingRegistrar {
        fn watch_additional_files(&mut self, paths: BTreeSet<PathBuf>) -> Vec<PathBuf> {
            self.offered.lock().unwrap().push(paths);
            Vec::new()
        }
        fn sync_recursive_dir_watches(
            &mut self,
            _desired_roots: BTreeSet<PathBuf>,
            _skip_dir_names: &[String],
        ) -> Vec<PathBuf> {
            Vec::new()
        }
    }

    /// Issue #3179 — on the eager path the dev command replays the boot
    /// bundle's SSR dependencies into the registry BEFORE the orchestrator
    /// exists, and the boot hook then runs the whole eager render. Those
    /// dependencies must be offered to the watcher before the boot hook
    /// starts (the window the retired #1284 D4 extras used to cover), not
    /// only after it returns.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ssr_dependencies_in_the_registry_before_boot_are_registered_before_the_boot_hook() {
        let dep = PathBuf::from("/workspace/packages/data/value.json");
        let invalidation = crate::policy::RawImportInvalidation::default();
        invalidation.replace_ssr_module_deps([dep.clone()]);
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new("/workspace/apps/site", vec![PathBuf::from("pages")])
                .with_policy(
                    crate::policy::GranularityPolicy::default()
                        .with_raw_import_invalidation(invalidation),
                ),
            make_graph(),
            CountingPipeline::default(),
        );
        let registrar = RecordingRegistrar::default();
        let offered = Arc::clone(&registrar.offered);
        let seen_by_boot_hook = Arc::clone(&registrar.offered);
        let offered_before_boot: Arc<Mutex<Option<Vec<BTreeSet<PathBuf>>>>> =
            Arc::new(Mutex::new(None));
        let boot_snapshot = Arc::clone(&offered_before_boot);
        let dist = tempfile::tempdir().unwrap();
        let (tx, rx) = tokio::sync::mpsc::channel::<Change>(1);
        drop(tx);
        orch.run_drain_loop(
            noop_ctx(dist.path()),
            None,
            |_: &BuildOutcome| {},
            Some(
                move |_: &BuildOrchestrator<CountingPipeline>, _: &BuildContext| {
                    *boot_snapshot.lock().unwrap() =
                        Some(seen_by_boot_hook.lock().unwrap().clone());
                    None
                },
            ),
            registrar,
            rx,
        )
        .await
        .unwrap();

        let before_boot = offered_before_boot
            .lock()
            .unwrap()
            .clone()
            .expect("the boot hook must run");
        assert_eq!(
            before_boot.len(),
            1,
            "exactly the pre-boot registration ran before the boot hook"
        );
        assert!(
            before_boot[0].contains(&dep),
            "a registry dependency published before the orchestrator must be offered \
             before the boot hook: {:?}",
            before_boot[0]
        );
        assert_eq!(
            offered.lock().unwrap().len(),
            2,
            "the post-boot registration still runs"
        );
    }

    /// Issue #3162 item 4 — the deferred/cold boot publishes its SSR
    /// dependencies from INSIDE the boot hook (the deferred
    /// `refresh_bundle_and_routes`). The post-boot registration must see that
    /// publication, so those dependencies are watched before the first tick.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ssr_dependencies_published_by_the_boot_hook_are_registered_after_boot() {
        let dep = PathBuf::from("/proj/packages/data/value.json");
        let invalidation = crate::policy::RawImportInvalidation::default();
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new("/proj", vec![PathBuf::from("pages")]).with_policy(
                crate::policy::GranularityPolicy::default()
                    .with_raw_import_invalidation(invalidation.clone()),
            ),
            make_graph(),
            CountingPipeline::default(),
        );
        let registrar = RecordingRegistrar::default();
        let offered = Arc::clone(&registrar.offered);
        let dist = tempfile::tempdir().unwrap();
        let (tx, rx) = tokio::sync::mpsc::channel::<Change>(1);
        drop(tx);
        let boot_dep = dep.clone();
        orch.run_drain_loop(
            noop_ctx(dist.path()),
            None,
            |_: &BuildOutcome| {},
            Some(
                move |_: &BuildOrchestrator<CountingPipeline>, _: &BuildContext| {
                    invalidation.replace_ssr_module_deps([boot_dep]);
                    None
                },
            ),
            registrar,
            rx,
        )
        .await
        .unwrap();

        let offered = offered.lock().unwrap();
        assert_eq!(
            offered.len(),
            2,
            "the pre-boot (#3179) and post-boot registrations both ran"
        );
        assert!(
            offered[0].is_empty(),
            "nothing was published before the boot hook: {:?}",
            offered[0]
        );
        assert!(
            offered[1].contains(&dep),
            "the boot hook's SSR publication must be offered to the watcher: {:?}",
            offered[1]
        );
    }

    /// Issue #3190 — a registrar that reports every offered file's parent as
    /// newly watched, the way the real watcher does for a directory it did
    /// not cover before.
    #[derive(Default)]
    struct ParentWatchingRegistrar {
        watched: BTreeSet<PathBuf>,
    }
    impl DynamicWatchRegistrar for ParentWatchingRegistrar {
        fn watch_additional_files(&mut self, paths: BTreeSet<PathBuf>) -> Vec<PathBuf> {
            paths
                .iter()
                .filter_map(|path| path.parent().map(Path::to_path_buf))
                .filter(|parent| self.watched.insert(parent.clone()))
                .collect()
        }
        fn sync_recursive_dir_watches(
            &mut self,
            _desired_roots: BTreeSet<PathBuf>,
            _skip_dir_names: &[String],
        ) -> Vec<PathBuf> {
            Vec::new()
        }
    }

    fn set_mtime_3190(path: &Path, mtime: std::time::SystemTime) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
    }

    /// Run the drain loop over a closed event channel — no filesystem event
    /// ever arrives — and return the plans the pipeline was asked to apply.
    async fn drain_without_events_3190(
        root: &Path,
        invalidation: crate::policy::RawImportInvalidation,
        boot: impl FnOnce(&BuildOrchestrator<CountingPipeline>, &BuildContext) -> Option<BuildOutcome>,
    ) -> Vec<RebuildPlan> {
        let pipeline = CountingPipeline::default();
        let applies = Arc::clone(&pipeline.applies);
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new(root, vec![PathBuf::from("pages")]).with_policy(
                crate::policy::GranularityPolicy::default()
                    .with_raw_import_invalidation(invalidation),
            ),
            Arc::new(Mutex::new(DependencyGraph::new())),
            pipeline,
        );
        let dist = tempfile::tempdir().unwrap();
        let (tx, rx) = tokio::sync::mpsc::channel::<Change>(1);
        drop(tx);
        orch.run_drain_loop(
            noop_ctx(dist.path()),
            None,
            |_: &BuildOutcome| {},
            Some(boot),
            ParentWatchingRegistrar::default(),
            rx,
        )
        .await
        .unwrap();
        let plans = applies.lock().unwrap().clone();
        plans
    }

    /// Issue #3190 (#3181) — on the eager boot the SSR bundle reads its
    /// dependencies before `ready` and the watcher is armed after it, so an
    /// edit in between produces no event. The drain loop must still rebuild
    /// for it; an edit that predates the read must not trigger a rebuild.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ssr_dependency_edited_before_the_watch_armed_is_rebuilt_without_an_event() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let dep = root.join("packages/data/value.json");
        std::fs::create_dir_all(dep.parent().unwrap()).unwrap();
        std::fs::write(&dep, "{}").unwrap();
        let read_since = std::time::SystemTime::now();

        set_mtime_3190(&dep, read_since - Duration::from_secs(5));
        let invalidation = crate::policy::RawImportInvalidation::default();
        invalidation.replace_ssr_module_deps_read_since([dep.clone()], read_since);
        let plans = drain_without_events_3190(&root, invalidation, |_, _| None).await;
        assert!(
            plans.is_empty(),
            "an edit the bundle already read must not rebuild: {plans:?}"
        );

        set_mtime_3190(&dep, read_since + Duration::from_secs(1));
        let invalidation = crate::policy::RawImportInvalidation::default();
        invalidation.replace_ssr_module_deps_read_since([dep.clone()], read_since);
        let plans = drain_without_events_3190(&root, invalidation, |_, _| None).await;
        assert_eq!(plans.len(), 1, "{plans:?}");
        assert!(
            plans[0].ssr_reload_needed,
            "the unobserved edit must reload the SSR host: {plans:?}"
        );
    }

    /// Issue #3190 — the deferred/cold boot publishes its SSR dependencies
    /// from inside the boot hook, and the post-boot registration arms their
    /// parent watches afterwards. An edit made in between must be rebuilt.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ssr_dependency_edited_before_its_post_boot_watch_is_rebuilt_without_an_event() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let dep = root.join("packages/data/value.json");
        std::fs::create_dir_all(dep.parent().unwrap()).unwrap();
        std::fs::write(&dep, "{}").unwrap();
        let invalidation = crate::policy::RawImportInvalidation::default();
        let publisher = invalidation.clone();
        let boot_dep = dep.clone();
        let plans = drain_without_events_3190(&root, invalidation, move |_, _| {
            let read_since = std::time::SystemTime::now();
            publisher.replace_ssr_module_deps_read_since([boot_dep.clone()], read_since);
            set_mtime_3190(&boot_dep, read_since + Duration::from_secs(1));
            None
        })
        .await;
        assert_eq!(plans.len(), 1, "{plans:?}");
        assert!(plans[0].ssr_reload_needed, "{plans:?}");
    }

    /// Issue #3201 — publish `dep` into one file-shaped set with a read start.
    type Publish3201 = fn(&crate::policy::RawImportInvalidation, PathBuf, std::time::SystemTime);

    /// Issue #3201 — the #3190 reconcile generalised to one set: an edit made
    /// after the set's publisher started reading, with no watcher event, is
    /// rebuilt (by the pipeline `rerun` names), and an unedited file is not.
    async fn assert_set_edited_before_the_watch_armed_3201(
        publish: Publish3201,
        rerun: fn(&RebuildPlan) -> bool,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let dep = root.join("packages/shared/dep.ts");
        std::fs::create_dir_all(dep.parent().unwrap()).unwrap();
        std::fs::write(&dep, "export const v = 1;").unwrap();
        let read_since = std::time::SystemTime::now();

        set_mtime_3190(&dep, read_since - Duration::from_secs(5));
        let invalidation = crate::policy::RawImportInvalidation::default();
        publish(&invalidation, dep.clone(), read_since);
        let plans = drain_without_events_3190(&root, invalidation, |_, _| None).await;
        assert!(
            plans.is_empty(),
            "a file the pass already read must not rebuild: {plans:?}"
        );

        set_mtime_3190(&dep, read_since + Duration::from_secs(1));
        let invalidation = crate::policy::RawImportInvalidation::default();
        publish(&invalidation, dep.clone(), read_since);
        let plans = drain_without_events_3190(&root, invalidation, |_, _| None).await;
        assert_eq!(plans.len(), 1, "{plans:?}");
        assert!(plans[0].triggers.contains(&dep), "{plans:?}");
        assert!(
            rerun(&plans[0]),
            "the unobserved edit must rerun its owning pipeline: {plans:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn islands_dependency_edited_before_the_watch_armed_is_rebuilt_3201() {
        assert_set_edited_before_the_watch_armed_3201(
            |inv, dep, since| inv.replace_islands_read_since([dep], since),
            |plan| plan.rerun_islands,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn client_script_raw_target_edited_before_the_watch_armed_is_rebuilt_3201() {
        assert_set_edited_before_the_watch_armed_3201(
            |inv, dep, since| inv.replace_client_scripts_read_since([dep], since),
            |plan| plan.rerun_client_scripts,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn client_script_worker_edited_before_the_watch_armed_is_rebuilt_3201() {
        assert_set_edited_before_the_watch_armed_3201(
            |inv, dep, since| inv.replace_client_script_workers_read_since([dep], since),
            |plan| plan.rerun_client_scripts,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn client_script_sibling_edited_before_the_watch_armed_is_rebuilt_3201() {
        assert_set_edited_before_the_watch_armed_3201(
            |inv, dep, since| inv.replace_client_script_siblings_read_since([dep], since),
            |plan| plan.rerun_client_scripts,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn plugin_watch_file_edited_before_the_watch_armed_is_rebuilt_3201() {
        assert_set_edited_before_the_watch_armed_3201(
            |inv, dep, since| inv.replace_plugin_watch_files_read_since([dep], since),
            |plan| plan.rerun_islands && plan.rerun_client_scripts,
        )
        .await;
    }

    /// Issue #3201 — files zfb writes itself (`<project>/.zfb/`, a staged
    /// shadow copy the islands / client-script sibling sets can fall back to,
    /// `node_modules`) never produce a synthesized change, however recent
    /// their mtime; a user file published beside them still does.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn zfb_written_files_never_synthesize_a_change_3201() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let zfb_written = [
            root.join(".zfb/staged.json"),
            root.join("tmp/zfb-shadow-session-abc/lib/dep.ts"),
            root.join("tmp/zfb-islands-shadow-abc/lib/dep.ts"),
            root.join("tmp/zfb-client-preprocess-abc/lib/dep.ts"),
            root.join("node_modules/pkg/index.js"),
        ];
        let user_file = root.join("packages/shared/dep.ts");
        let read_since = std::time::SystemTime::now();
        for file in zfb_written.iter().chain([&user_file]) {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "x").unwrap();
            set_mtime_3190(file, read_since + Duration::from_secs(1));
        }

        let invalidation = crate::policy::RawImportInvalidation::default();
        invalidation.set_zfb_written_roots([root.join(".zfb")]);
        invalidation.replace_islands_read_since(zfb_written.clone(), read_since);
        invalidation.replace_client_script_siblings_read_since(zfb_written.clone(), read_since);
        let plans = drain_without_events_3190(&root, invalidation.clone(), |_, _| None).await;
        assert!(plans.is_empty(), "{plans:?}");

        invalidation.replace_client_script_siblings_read_since(
            zfb_written.iter().cloned().chain([user_file.clone()]),
            read_since,
        );
        let plans = drain_without_events_3190(&root, invalidation, |_, _| None).await;
        assert_eq!(plans.len(), 1, "{plans:?}");
        assert_eq!(plans[0].triggers, vec![user_file], "{plans:?}");
    }

    /// Epic #3197 review — a registrar whose Nth `watch_additional_files`
    /// call runs the Nth scripted step and returns what it names as newly
    /// watched (nothing once the script runs out). Calls: pre-boot (#3179),
    /// post-boot, then one after every tick.
    struct ScriptedRegistrar {
        steps: std::collections::VecDeque<Box<dyn FnOnce() -> Vec<PathBuf> + Send>>,
    }
    impl ScriptedRegistrar {
        fn new(steps: Vec<Box<dyn FnOnce() -> Vec<PathBuf> + Send>>) -> Self {
            Self {
                steps: steps.into(),
            }
        }
    }
    impl DynamicWatchRegistrar for ScriptedRegistrar {
        fn watch_additional_files(&mut self, _paths: BTreeSet<PathBuf>) -> Vec<PathBuf> {
            self.steps
                .pop_front()
                .map(|step| step())
                .unwrap_or_default()
        }
        fn sync_recursive_dir_watches(
            &mut self,
            _desired_roots: BTreeSet<PathBuf>,
            _skip_dir_names: &[String],
        ) -> Vec<PathBuf> {
            Vec::new()
        }
    }

    /// Run the drain loop with `events` already queued (then the channel
    /// closes) and return the plans the pipeline was asked to apply.
    async fn drain_scripted_3197(
        root: &Path,
        invalidation: crate::policy::RawImportInvalidation,
        boot: impl FnOnce(&BuildOrchestrator<CountingPipeline>, &BuildContext) -> Option<BuildOutcome>,
        registrar: ScriptedRegistrar,
        events: Vec<Change>,
    ) -> Vec<RebuildPlan> {
        let pipeline = CountingPipeline::default();
        let applies = Arc::clone(&pipeline.applies);
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new(root, vec![PathBuf::from("pages")]).with_policy(
                crate::policy::GranularityPolicy::default()
                    .with_raw_import_invalidation(invalidation),
            ),
            Arc::new(Mutex::new(DependencyGraph::new())),
            pipeline,
        );
        let dist = tempfile::tempdir().unwrap();
        let (tx, rx) = tokio::sync::mpsc::channel::<Change>(events.len().max(1));
        for event in events {
            tx.send(event).await.unwrap();
        }
        drop(tx);
        orch.run_drain_loop(
            noop_ctx(dist.path()),
            None,
            |_: &BuildOutcome| {},
            Some(boot),
            registrar,
            rx,
        )
        .await
        .unwrap();
        let plans = applies.lock().unwrap().clone();
        plans
    }

    /// A plugin watch file published (stamped once, at boot) under
    /// `data/nav/`, unedited since the boot read.
    fn plugin_watch_file_fixture_3197() -> (
        tempfile::TempDir,
        PathBuf,
        PathBuf,
        std::time::SystemTime,
        crate::policy::RawImportInvalidation,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let menu = root.join("data/nav/menu.json");
        std::fs::create_dir_all(menu.parent().unwrap()).unwrap();
        std::fs::write(&menu, "{}").unwrap();
        let read_since = std::time::SystemTime::now();
        set_mtime_3190(&menu, read_since - Duration::from_secs(5));
        let invalidation = crate::policy::RawImportInvalidation::default();
        invalidation.replace_plugin_watch_files_read_since([menu.clone()], read_since);
        (tmp, root, menu, read_since, invalidation)
    }

    /// Epic #3197 review — the plugin watch file is edited after boot and the
    /// watcher delivers that edit (tick 1). When `data/` later becomes newly
    /// watched, the reconcile must not synthesize the same edit again: that
    /// would be a second islands + client-scripts rebuild and a transient
    /// `/__zfb/ready` not-ready for an edit already served.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn plugin_watch_file_edit_delivered_by_an_event_is_not_reconciled_again() {
        let (_tmp, root, menu, read_since, invalidation) = plugin_watch_file_fixture_3197();
        let edited = menu.clone();
        let data_dir = root.join("data");
        let plans = drain_scripted_3197(
            &root,
            invalidation,
            move |_, _| {
                set_mtime_3190(&edited, read_since + Duration::from_secs(1));
                None
            },
            ScriptedRegistrar::new(vec![
                Box::new(Vec::new),
                Box::new(Vec::new),
                Box::new(move || vec![data_dir]),
            ]),
            vec![Change::new(menu.clone(), ChangeKind::Modified)],
        )
        .await;
        assert_eq!(plans.len(), 1, "only the real event may rebuild: {plans:?}");
        assert_eq!(plans[0].triggers, vec![menu], "{plans:?}");
    }

    /// Epic #3197 review — after the delivered edit, a genuine second edit
    /// that no event reported (its directory was not yet watched) is
    /// reconciled once, and a further newly watched ancestor does not report
    /// it again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_later_genuine_edit_is_reconciled_exactly_once() {
        let (_tmp, root, menu, read_since, invalidation) = plugin_watch_file_fixture_3197();
        let edited = menu.clone();
        let second_edit = menu.clone();
        let data_dir = root.join("data");
        let root_dir = root.clone();
        let plans = drain_scripted_3197(
            &root,
            invalidation,
            move |_, _| {
                set_mtime_3190(&edited, read_since + Duration::from_secs(1));
                None
            },
            ScriptedRegistrar::new(vec![
                Box::new(Vec::new),
                Box::new(Vec::new),
                Box::new(move || {
                    set_mtime_3190(&second_edit, read_since + Duration::from_secs(2));
                    vec![data_dir]
                }),
                Box::new(move || vec![root_dir]),
            ]),
            vec![Change::new(menu.clone(), ChangeKind::Modified)],
        )
        .await;
        assert_eq!(
            plans.len(),
            2,
            "the real event, then the second edit once: {plans:?}"
        );
        for plan in &plans {
            assert_eq!(plan.triggers, vec![menu.clone()], "{plans:?}");
        }
    }

    /// Issues #3190 / #3201 / #3202 with the memo — an edit made before the
    /// watcher armed is still reconciled, and exactly once: neither the
    /// post-boot registration's newly watched parent nor a later newly
    /// watched ancestor reports it again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_edit_before_the_watch_armed_is_reconciled_exactly_once() {
        let (_tmp, root, menu, read_since, invalidation) = plugin_watch_file_fixture_3197();
        set_mtime_3190(&menu, read_since + Duration::from_secs(1));
        let nav_dir = menu.parent().unwrap().to_path_buf();
        let data_dir = root.join("data");
        let plans = drain_scripted_3197(
            &root,
            invalidation,
            |_, _| None,
            ScriptedRegistrar::new(vec![
                Box::new(Vec::new),
                Box::new(move || vec![nav_dir]),
                Box::new(move || vec![data_dir]),
            ]),
            Vec::new(),
        )
        .await;
        assert_eq!(plans.len(), 1, "{plans:?}");
        assert_eq!(plans[0].triggers, vec![menu], "{plans:?}");
        assert!(
            plans[0].rerun_islands && plans[0].rerun_client_scripts,
            "{plans:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn client_raw_dependency_outside_boot_roots_survives_edit_delete_and_recreate() {
        use std::time::Duration;

        async fn next_kind_for(
            rx: &mut tokio::sync::mpsc::Receiver<zfb_watcher::Change>,
            target: &Path,
        ) -> Option<ChangeKind> {
            tokio::time::timeout(Duration::from_secs(3), async {
                while let Some(change) = rx.recv().await {
                    if change.path == target {
                        return Some(change.kind);
                    }
                }
                None
            })
            .await
            .ok()
            .flatten()
        }

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("pages")).unwrap();
        std::fs::create_dir_all(root.join("lib")).unwrap();
        let payload = root.join("lib/client-payload.txt");
        std::fs::write(&payload, "generation one\n").unwrap();

        let invalidation = crate::policy::RawImportInvalidation::default();
        invalidation.replace_client_scripts([payload.clone()]);
        let policy =
            crate::policy::GranularityPolicy::default().with_raw_import_invalidation(invalidation);
        assert!(policy.dynamic_dependency_paths().contains(&payload));
        assert!(policy.is_client_script_raw_target(&payload));
        assert!(!policy.is_client_script_worker_target(&payload));
        assert!(!policy.is_islands_dependency(&payload));

        let (mut watcher, mut rx) = Watcher::start_with_debounce(
            &root,
            std::iter::once("pages"),
            Duration::from_millis(50),
        )
        .unwrap();
        register_dynamic_dependency_watches(&mut watcher, &root, &policy, &[]);

        // `lib/` is deliberately absent from the recursive boot roots. The
        // client raw snapshot must register its parent dynamically and keep
        // that parent alive while the terminal file is missing. Prove that
        // watch is genuinely live with a sentinel handshake instead of a
        // fixed settle sleep (see `settle_watch_with_sentinels`).
        settle_watch_with_sentinels(&mut rx, payload.parent().unwrap(), "client-raw").await;

        std::fs::write(&payload, "generation two\n").unwrap();
        assert!(
            matches!(
                next_kind_for(&mut rx, &payload).await,
                Some(ChangeKind::Created | ChangeKind::Modified)
            ),
            "outside-root client raw edit must reach the watcher"
        );

        std::fs::remove_file(&payload).unwrap();
        assert_eq!(
            next_kind_for(&mut rx, &payload).await,
            Some(ChangeKind::Removed),
            "watching the raw target parent must preserve delete visibility"
        );

        std::fs::write(&payload, "generation three\n").unwrap();
        assert!(
            matches!(
                next_kind_for(&mut rx, &payload).await,
                Some(ChangeKind::Created | ChangeKind::Modified)
            ),
            "watching the raw target parent must preserve recreate recovery"
        );
        watcher.shutdown().await;
    }

    /// Issue #1802 (epic #1799, gap (a)): `register_dynamic_dependency_watches`
    /// reconciles the policy's CSS sibling-mirror-root set through
    /// `Watcher::sync_recursive_dir_watches` every tick. The first call over
    /// a root outside the boot recursive roots must register it (the
    /// `watch-extra registered:` signal, returned here directly rather than
    /// scraped from `ZFB_DEV_TIMING` output) AND that registration must be
    /// genuinely live, not just recorded. A second call against the
    /// UNCHANGED policy must be a no-op: no re-emitted signal for a root
    /// already known.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn css_mirror_root_reconciliation_is_idempotent_and_watches_new_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("pages")).unwrap();
        let sibling = root.join("sibling");
        std::fs::create_dir_all(&sibling).unwrap();

        let invalidation = crate::policy::RawImportInvalidation::default();
        invalidation.replace_css_mirror_roots([sibling.clone()]);
        let policy =
            crate::policy::GranularityPolicy::default().with_raw_import_invalidation(invalidation);
        assert!(policy.css_mirror_root_paths().contains(&sibling));

        let (mut watcher, mut rx) = Watcher::start_with_debounce(
            &root,
            std::iter::once("pages"),
            Duration::from_millis(50),
        )
        .unwrap();

        // `sibling/` is deliberately absent from the recursive boot roots
        // (only `pages/` is watched at boot). The first reconciliation must
        // report it as newly watched.
        let first = register_dynamic_dependency_watches(&mut watcher, &root, &policy, &[]);
        assert!(
            first.contains(&sibling),
            "the first reconciliation must report the mirror root as newly watched: {first:?}"
        );

        // Prove it's genuinely live, not just recorded in a registration set
        // — a sentinel handshake instead of a fixed settle sleep (see
        // `settle_watch_with_sentinels`).
        settle_watch_with_sentinels(&mut rx, &sibling, "css-mirror-root").await;
        let marker = sibling.join("marker.txt");
        std::fs::write(&marker, b"one").unwrap();
        let observed = tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(change) = rx.recv().await {
                // Exact-path filter: the sentinels above also live under
                // `sibling/`, so a `starts_with(&sibling)` predicate could
                // let a straggler sentinel satisfy this wait instead of the
                // real marker write.
                if change.path == marker {
                    return Some(change.kind);
                }
            }
            None
        })
        .await
        .expect("a write under the newly-registered mirror root must reach the watcher");
        assert!(
            matches!(observed, Some(ChangeKind::Created | ChangeKind::Modified)),
            "expected a Created/Modified event under the mirror root, got {observed:?}"
        );

        // A second reconciliation against the SAME unchanged policy must not
        // re-report the root — it is already known/watched.
        let second = register_dynamic_dependency_watches(&mut watcher, &root, &policy, &[]);
        assert!(
            second.is_empty(),
            "reconciling an unchanged mirror-root set must not re-emit the \
             `watch-extra registered:` signal: {second:?}"
        );

        watcher.shutdown().await;
    }

    #[test]
    fn live_worker_closure_outside_islands_roots_survives_edit_delete_and_next_generation() {
        use zfb_watcher::ChangeKind;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("pages/workers")).unwrap();
        std::fs::create_dir_all(root.join("lib")).unwrap();
        let worker = root.join("pages/workers/search.worker.ts");
        let helper = root.join("lib/tokenize.ts");
        let raw = root.join("lib/dictionary.txt");
        let css = root.join("lib/worker.css");
        for path in [&worker, &helper, &raw, &css] {
            std::fs::write(path, "generation one\n").unwrap();
        }

        let invalidation = crate::policy::RawImportInvalidation::default();
        invalidation.replace_islands([worker.clone(), helper.clone(), raw.clone(), css.clone()]);
        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let config = OrchestratorConfig::new(&root, vec![PathBuf::from("pages")]).with_policy(
            crate::policy::GranularityPolicy::default()
                .with_raw_import_invalidation(invalidation.clone()),
        );
        let orch = BuildOrchestrator::new(config, make_graph(), pipeline);
        let dist = tempfile::tempdir().unwrap();

        // Tick 1: a helper under lib/ is neither a default islands candidate
        // nor a watcher boot root, but the live worker closure marks it.
        orch.tick_with_kinds(
            vec![(helper.clone(), ChangeKind::Modified)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();
        assert!(applies.lock().unwrap().last().unwrap().rerun_islands);

        // Tick 2: deletion takes the removed-path planning branch. The
        // lexical dependency alias remains registered even though
        // canonicalisation now fails, so islands still reruns.
        std::fs::remove_file(&helper).unwrap();
        orch.tick_with_kinds(
            vec![(helper.clone(), ChangeKind::Removed)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();
        assert!(applies.lock().unwrap().last().unwrap().rerun_islands);

        // The next successful preprocessing generation atomically replaces
        // the graph: recreated/new dependencies trigger, stale ones stop.
        std::fs::write(&helper, "generation two\n").unwrap();
        let next = root.join("lib/stemmer.ts");
        std::fs::write(&next, "generation two\n").unwrap();
        invalidation.replace_islands([worker, helper.clone(), css, next.clone()]);
        assert!(orch.plan_for_changes([helper]).rerun_islands);
        assert!(orch.plan_for_changes([next]).rerun_islands);
        assert!(
            !orch.plan_for_changes([raw]).rerun_islands,
            "paths absent from the replacement graph must not stay stale"
        );
    }

    /// `initial_build` on an empty graph (no pages) is a clean no-op,
    /// not an error — the dev server still boots (e.g. an SSR-only
    /// project) so the user can poke at it.
    #[test]
    fn initial_build_on_empty_graph_is_noop() {
        use crate::pipeline::BuildContext;
        use tempfile::tempdir;

        let graph = Arc::new(Mutex::new(DependencyGraph::new()));
        let dist = tempdir().expect("tempdir");
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new("/proj", vec![PathBuf::from("pages")]),
            graph,
            CountingPipeline::default(),
        );
        let ctx = BuildContext {
            dist_root: dist.path().to_path_buf(),
            render_pages: Arc::new(|_, _| Ok(vec![])),
            run_css: None,
            run_islands: None,
            run_client_scripts: None,
            reload_renderer: None,
        };
        assert!(
            orch.initial_build(&ctx).expect("must not error").is_none(),
            "empty graph must yield Ok(None)",
        );
    }

    // Issue #2100 (Dev Supervision epic #2099 Sub #2100): Level-1 unit
    // coverage for the two fault-injection knobs' pure parse/decision
    // functions, per zudo-test-wisdom — these don't need a booted dev
    // server to exercise the parse/decision logic.

    #[test]
    fn verbatim_drive_prefix_strips_only_drive_paths() {
        assert_eq!(
            strip_verbatim_drive_prefix(r"\\?\C:\site\pages/index.tsx"),
            Some(r"C:\site\pages/index.tsx")
        );
        assert_eq!(strip_verbatim_drive_prefix(r"\\?\d:\"), Some(r"d:\"));
        for unchanged in [
            r"C:\site\pages\index.tsx",
            r"\\?\UNC\server\share\index.tsx",
            r"\\?\C:",
            r"\\?\Volume{0123}\index.tsx",
            "/site/pages/index.tsx",
        ] {
            assert_eq!(strip_verbatim_drive_prefix(unchanged), None, "{unchanged}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn forced_created_key_matches_the_watcher_spelling_of_a_canonical_path() {
        assert_eq!(
            forced_created_match_key(Path::new(r"\\?\C:\site\pages/index.tsx")),
            forced_created_match_key(Path::new(r"C:\site\pages\index.tsx"))
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn forced_created_key_is_the_given_path_off_windows() {
        for path in ["/site/pages/index.tsx", r"\\?\C:\site\pages\index.tsx"] {
            assert_eq!(
                forced_created_match_key(Path::new(path)),
                PathBuf::from(path)
            );
        }
    }

    #[test]
    fn orch_panic_on_tick_armed_unset_is_not_armed() {
        assert!(!orch_panic_on_tick_armed(None));
    }

    #[test]
    fn orch_panic_on_tick_armed_set_invalid_falsy_values_are_not_armed() {
        assert!(!orch_panic_on_tick_armed(Some("")));
        assert!(!orch_panic_on_tick_armed(Some("0")));
        assert!(!orch_panic_on_tick_armed(Some("false")));
        assert!(!orch_panic_on_tick_armed(Some("FALSE")));
        assert!(!orch_panic_on_tick_armed(Some("  ")));
    }

    #[test]
    fn orch_panic_on_tick_armed_set_valid_is_armed() {
        assert!(orch_panic_on_tick_armed(Some("1")));
        assert!(orch_panic_on_tick_armed(Some("true")));
        assert!(orch_panic_on_tick_armed(Some("yes")));
    }

    #[test]
    fn orch_stop_ms_decision_unset_is_none() {
        assert_eq!(orch_stop_ms_decision(None), None);
    }

    #[test]
    fn orch_stop_ms_decision_set_invalid_is_none() {
        assert_eq!(orch_stop_ms_decision(Some("")), None);
        assert_eq!(orch_stop_ms_decision(Some("  ")), None);
        assert_eq!(orch_stop_ms_decision(Some("not-a-number")), None);
        assert_eq!(orch_stop_ms_decision(Some("-5")), None);
        assert_eq!(orch_stop_ms_decision(Some("12.5")), None);
    }

    #[test]
    fn orch_stop_ms_decision_set_valid_parses() {
        assert_eq!(orch_stop_ms_decision(Some("250")), Some(250));
        assert_eq!(orch_stop_ms_decision(Some(" 250 ")), Some(250));
    }

    /// Boundary value: `STOP_MS=0` is a VALID, armed value (fires on the
    /// very next drain-loop poll after the boot hook completes) — not
    /// treated the same as unset.
    #[test]
    fn orch_stop_ms_decision_boundary_zero_is_armed() {
        assert_eq!(orch_stop_ms_decision(Some("0")), Some(0));
    }

    /// `recv_with_stop_deadline` with no deadline is a plain passthrough to
    /// `rx.recv()` — proves the knob is provably inert when unset, without
    /// needing to boot a real orchestrator/watcher.
    #[tokio::test]
    async fn recv_with_stop_deadline_none_is_plain_passthrough() {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Change>(1);
        tx.send(Change::new(
            PathBuf::from("/proj/pages/a.tsx"),
            ChangeKind::Modified,
        ))
        .await
        .expect("send");
        let got = recv_with_stop_deadline(&mut rx, None, None).await;
        assert_eq!(
            got.map(|c| c.path),
            Some(PathBuf::from("/proj/pages/a.tsx"))
        );
    }

    /// The `STOP_MS=0` boundary: an elapsed (already-past) deadline wins
    /// over the channel and returns `None` — the silent channel-close shape
    /// — even though the channel is never closed and never receives an
    /// item.
    #[tokio::test]
    async fn recv_with_stop_deadline_elapsed_deadline_returns_none() {
        let (_tx, mut rx) = tokio::sync::mpsc::channel::<Change>(1);
        let deadline = tokio::time::Instant::now();
        tokio::time::sleep(Duration::from_millis(5)).await;
        let got = recv_with_stop_deadline(&mut rx, Some(deadline), None).await;
        assert!(got.is_none(), "an elapsed deadline must return None");
    }

    /// An absent stop file never fires: the channel's item still arrives.
    #[tokio::test]
    async fn recv_with_stop_file_absent_passes_changes_through() {
        let dir = tempfile::tempdir().expect("tempdir");
        let stop = dir.path().join("stop");
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Change>(1);
        tx.send(Change::new(
            PathBuf::from("/proj/pages/a.tsx"),
            ChangeKind::Modified,
        ))
        .await
        .expect("send");
        let got = recv_with_stop_deadline(&mut rx, None, Some(&stop)).await;
        assert_eq!(
            got.map(|c| c.path),
            Some(PathBuf::from("/proj/pages/a.tsx"))
        );
    }

    /// Creating the stop file returns `None` (the silent channel-close
    /// shape) while the channel stays open and empty.
    #[tokio::test]
    async fn recv_with_stop_file_returns_none_once_the_file_exists() {
        let dir = tempfile::tempdir().expect("tempdir");
        let stop = dir.path().join("stop");
        let (_tx, mut rx) = tokio::sync::mpsc::channel::<Change>(1);
        let writer = {
            let stop = stop.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(20)).await;
                std::fs::write(&stop, "").expect("create stop file");
            })
        };
        let got = tokio::time::timeout(
            Duration::from_secs(10),
            recv_with_stop_deadline(&mut rx, None, Some(&stop)),
        )
        .await
        .expect("the stop file must end the wait");
        assert!(got.is_none(), "an existing stop file must return None");
        writer.await.expect("writer task");
    }

    // ── Pre-tick plugin-refresh hook (issue #2169, epic #2166) ──────────

    /// Policy whose plugin watch-file registry contains exactly `paths`.
    fn policy_with_plugin_watch_files(
        paths: impl IntoIterator<Item = PathBuf>,
    ) -> crate::policy::GranularityPolicy {
        let invalidation = crate::policy::RawImportInvalidation::default();
        invalidation.replace_plugin_watch_files(paths);
        crate::policy::GranularityPolicy::default().with_raw_import_invalidation(invalidation)
    }

    #[test]
    fn pre_tick_refresh_applies_only_for_registered_plugin_watch_paths() {
        let watched = PathBuf::from("/ext/data/watched.json");
        let policy = policy_with_plugin_watch_files([watched.clone()]);
        let unrelated = PathBuf::from("/proj/pages/index.tsx");

        // Kind-agnostic: a Removed watched path still gates the refresh in
        // (the failing loader re-invocation + pending-retry queueing is the
        // refresh fn's own delete→recreate recovery contract).
        for kind in [
            ChangeKind::Created,
            ChangeKind::Modified,
            ChangeKind::Removed,
        ] {
            assert!(
                pre_tick_refresh_applies(&policy, &[(watched.clone(), kind)]),
                "a watched path must gate the refresh in regardless of kind ({kind:?})"
            );
        }
        // A mixed batch with one watched member applies.
        assert!(pre_tick_refresh_applies(
            &policy,
            &[
                (unrelated.clone(), ChangeKind::Modified),
                (watched.clone(), ChangeKind::Modified),
            ]
        ));
        // No watched member — skip.
        assert!(!pre_tick_refresh_applies(
            &policy,
            &[(unrelated.clone(), ChangeKind::Modified)]
        ));
        // Empty registry (pluginless project, or no loader declared
        // `watchFiles`) — never applies.
        let empty_policy = crate::policy::GranularityPolicy::default();
        assert!(!pre_tick_refresh_applies(
            &empty_policy,
            &[(watched, ChangeKind::Modified)]
        ));
    }

    /// A plugin watch-file change must conservatively rerun every
    /// virtual-module consumer (islands, client scripts, CSS scan, SSR
    /// reload) regardless of the path's class — the pre-tick refresh only
    /// updates the STORE; these flags are what ship the refreshed source
    /// (codex review, #2169). Page selection is widened to
    /// `PageSelection::All` for the same reason (#2181) — see
    /// `plugin_watch_file_change_invalidates_prerendered_pages` for the
    /// in-root `Unclassified` shape that made it necessary.
    #[test]
    fn plugin_watch_file_change_reruns_all_virtual_module_consumers() {
        let watched_external = PathBuf::from("/ext/data/watched.json");
        let watched_asset = PathBuf::from("/proj/public/blob.bin");
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new(
                "/proj",
                vec![PathBuf::from("pages"), PathBuf::from("content")],
            )
            .with_policy(policy_with_plugin_watch_files([
                watched_external.clone(),
                watched_asset.clone(),
            ])),
            make_graph(),
            CountingPipeline::default(),
        );

        // Out-of-root watch file: External classification — All pages +
        // SSR reload as before, PLUS all three consumer flags.
        let plan = orch.plan_for_changes(vec![watched_external]);
        assert!(plan.pages.is_all(), "External page selection must stay All");
        assert!(plan.ssr_reload_needed);
        assert!(plan.rerun_islands, "islands consume virtual-module source");
        assert!(
            plan.rerun_client_scripts,
            "client scripts consume virtual-module source"
        );
        assert!(
            plan.rerun_css,
            "the CSS scan consumes virtual-module source"
        );

        // In-root `public/**` watch file: Asset classification alone would
        // be a NO-OP plan — the refreshed store would never ship.
        let plan = orch.plan_for_changes(vec![watched_asset]);
        assert!(
            !plan.is_noop(),
            "an Asset-classified watch file must still produce a rebuilding tick"
        );
        assert!(plan.rerun_islands && plan.rerun_client_scripts && plan.rerun_css);
        assert!(plan.ssr_reload_needed);

        // Control: a NON-watched asset stays a no-op (the flags come from
        // watch-set membership, not from a loosened Asset arm).
        let plan = orch.plan_for_changes(vec![PathBuf::from("/proj/public/other.bin")]);
        assert!(plan.is_noop());
    }

    /// Issue #2181 — the in-root `Unclassified` shape that the #2170
    /// confirm e2e traced and deliberately routed around by making its
    /// fixture page SSR-only.
    ///
    /// A watch file under a project-root child directory that is not one of
    /// the recognized top segments (`pages`/`content`/`styles`/`data`/
    /// `public`/`components`/`layouts`/`lib`/`src`) and whose extension is
    /// not on the sniffing whitelist classifies as `PathClass::Unclassified`
    /// — NOT `External`, which is reserved for paths that fail
    /// `strip_prefix(project_root)`. That arm consults `graph.dirty_pages`
    /// only, and the loader reads the file through `node:fs`, so no
    /// dependency edge exists to consult: page selection came out EMPTY and
    /// a prerendered consumer page kept re-serving its stale committed HTML
    /// indefinitely. The plugin-watch block must therefore widen to
    /// `PageSelection::All` itself rather than relying on the class arms.
    #[test]
    fn plugin_watch_file_change_invalidates_prerendered_pages() {
        let watched = PathBuf::from("/proj/plugin-watched/note.txt");
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new(
                "/proj",
                vec![PathBuf::from("pages"), PathBuf::from("content")],
            )
            .with_policy(policy_with_plugin_watch_files([watched.clone()])),
            make_graph(),
            CountingPipeline::default(),
        );

        // Precondition: the graph knows nothing about this path, so the
        // `Unclassified` arm's `dirty_pages` contributes nothing. Asserted
        // directly so a future graph change can never make this test pass
        // for the wrong reason (an edge silently supplying the pages).
        assert_eq!(
            orch.graph.lock().unwrap().dirty_pages(&watched).as_pages(),
            Some(Vec::new()),
            "the fixture shape requires an edge-less watch file — the loader reads it via \
             `node:fs`, which no dependency edge can record"
        );

        let plan = orch.plan_for_changes(vec![watched]);
        assert!(
            plan.pages.is_all(),
            "an in-root Unclassified plugin watch file must invalidate every page — a \
             prerendered consumer of the refreshed virtual module has no other route to \
             staleness (issue #2181)"
        );
        assert!(plan.rerun_islands && plan.rerun_client_scripts && plan.rerun_css);
        assert!(plan.ssr_reload_needed);

        // Control: an unwatched sibling under the SAME unrecognized
        // directory stays a no-op with no pages at all — the widening comes
        // from watch-set membership, not from a loosened `Unclassified` arm.
        let plan = orch.plan_for_changes(vec![PathBuf::from("/proj/plugin-watched/other.txt")]);
        assert!(
            plan.is_noop(),
            "an unwatched in-root .txt must stay a no-op"
        );
        assert!(!plan.pages.is_all());
    }

    /// Issue #2181 (codex review of the #2181 fix) — the
    /// `external_invalidation` override branch (#1038) `continue`s before
    /// the classified-path fold, so an OUT-OF-ROOT watch file the hook
    /// returned a verdict for used to skip plugin-watch invalidation
    /// entirely: neither the consumer flags nor the page widening fired,
    /// and prerendered virtual-module consumers outside the hook's verdict
    /// stayed stale.
    ///
    /// The hook narrows page SELECTION only — never the asset-rebuild
    /// flags, the rule that branch's other `mark_*` re-applications already
    /// encode — and for a watch target it cannot inform page selection
    /// either: the virtual-module edge it would need does not exist in the
    /// graph (that is the premise of this whole issue). So the verdict is
    /// superseded by `All` here rather than honoured.
    ///
    /// Latent rather than live today: `grep -rn with_external_invalidation
    /// crates/zfb/src` finds no call site — the hook is an opt-in embedding
    /// API, so only an embedding consumer can reach this path.
    #[test]
    fn plugin_watch_target_invalidation_survives_external_hook_narrowing() {
        let watched = PathBuf::from("/srv/plugin-watched/note.txt");
        let hook: ExternalInvalidationHook =
            Arc::new(|_path: &Path| Some(vec![pid("/proj/pages/a.tsx")]));
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new(
                "/proj",
                vec![PathBuf::from("pages"), PathBuf::from("content")],
            )
            .with_policy(policy_with_plugin_watch_files([watched.clone()]))
            .with_external_invalidation(hook),
            make_graph(),
            CountingPipeline::default(),
        );

        let plan = orch.plan_for_changes(vec![watched]);
        assert!(
            plan.pages.is_all(),
            "a narrowing verdict must not shrink a plugin watch target's page set — the hook \
             cannot see virtual-module consumers, so honouring it would strand prerendered \
             pages outside the verdict"
        );
        assert!(plan.rerun_islands && plan.rerun_client_scripts && plan.rerun_css);
        assert!(plan.ssr_reload_needed);

        // Control: an out-of-root NON-watched path with the same hook still
        // narrows exactly as #1038 specifies — the override branch was not
        // broken wholesale into an always-All fallback.
        let plan = orch.plan_for_changes(vec![PathBuf::from("/srv/shared/styles/theme.css")]);
        match &plan.pages {
            PageSelection::Specific(s) => {
                assert_eq!(*s, BTreeSet::from([pid("/proj/pages/a.tsx")]));
            }
            other => unreachable!("expected the hook's narrowed verdict, got {other:?}"),
        }
    }

    /// Issue #2181 (P2) — a `Removed` watch file gets the same treatment.
    ///
    /// `tick_with_kinds` excludes every `Removed` path from
    /// `plan_for_changes` (the All-fallback would be wrong for a deletion),
    /// so the live-edit plugin-watch block is unreachable for a removal and
    /// the removed-path fold must mirror it. This matters because the
    /// pre-tick refresh gate is KIND-AGNOSTIC: the loader is re-invoked for
    /// a deleted watch file too, and one that intentionally handles a
    /// missing optional file publishes fallback source into the shared
    /// store — which nothing would rebuild or ship without these flags.
    ///
    /// Asserted through `CountingPipeline`'s recorded plan (the removal
    /// plan is built inside `tick_with_kinds` and never returned). Pages
    /// arrive already resolved by `resolve_all`, so the observable form of
    /// `All` is "every page the graph knows".
    #[test]
    fn removed_plugin_watch_file_reruns_consumers_and_invalidates_pages() {
        let watched = PathBuf::from("/proj/plugin-watched/note.txt");
        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new(
                "/proj",
                vec![PathBuf::from("pages"), PathBuf::from("content")],
            )
            .with_policy(policy_with_plugin_watch_files([watched.clone()])),
            make_graph(),
            pipeline,
        );
        let dist = tempfile::tempdir().unwrap();

        orch.tick_with_kinds(
            vec![(watched, ChangeKind::Removed)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();

        let plans = applies.lock().unwrap();
        let plan = plans
            .last()
            .expect("a removed plugin watch file must produce a non-noop tick, not be skipped");
        assert!(plan.rerun_islands, "islands consume virtual-module source");
        assert!(
            plan.rerun_client_scripts,
            "client scripts consume virtual-module source"
        );
        assert!(
            plan.rerun_css,
            "the CSS scan consumes virtual-module source"
        );
        assert!(plan.ssr_reload_needed);
        match &plan.pages {
            PageSelection::Specific(pages) => {
                let expected: std::collections::BTreeSet<PageId> = [
                    pid("/proj/pages/a.tsx"),
                    pid("/proj/pages/b.tsx"),
                    pid("/proj/pages/c.tsx"),
                ]
                .into_iter()
                .collect();
                assert_eq!(
                    *pages, expected,
                    "a removed watch file must invalidate every page (the resolved form of \
                     PageSelection::All) — `removed_consumers` is empty for an edge-less \
                     watch file, so nothing else would mark a prerendered consumer stale"
                );
            }
            PageSelection::All => unreachable!("resolve_all runs before the pipeline apply"),
        }
    }

    /// The plugin watch set is STATIC: populated once at boot, and — unlike
    /// `known_content`, which `tick_with_kinds`'s #1581 fold purges on every
    /// `Removed` — never ejected by a removal tick. Asserting this here pins
    /// the assumption the pre-tick gate relies on: after a watched file is
    /// deleted, the recreate event must still gate the refresh in (that
    /// recovery is what `plugin_refresh.rs`'s forced-failure tests exercise
    /// downstream of the gate).
    #[test]
    fn plugin_watch_set_is_static_across_removed_ticks() {
        let watched = PathBuf::from("/proj/data/watched.json");
        let pipeline = CountingPipeline::default();
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new(
                "/proj",
                vec![PathBuf::from("pages"), PathBuf::from("content")],
            )
            .with_policy(policy_with_plugin_watch_files([watched.clone()])),
            make_graph(),
            pipeline,
        );
        let dist = tempfile::tempdir().unwrap();

        orch.tick_with_kinds(
            vec![(watched.clone(), ChangeKind::Removed)],
            &noop_ctx(dist.path()),
            None,
        )
        .unwrap();

        assert!(
            orch.policy().is_plugin_watch_target(&watched),
            "a Removed tick must not purge the plugin watch set — it is boot-populated \
             and static (the #1581 Removed fold owns known_content, a different registry)"
        );
        assert!(
            pre_tick_refresh_applies(orch.policy(), &[(watched.clone(), ChangeKind::Created)]),
            "the delete→recreate event must still gate the pre-tick refresh in"
        );
    }

    #[tokio::test]
    async fn maybe_pre_tick_refresh_awaits_hook_to_completion_with_the_full_batch() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let watched = PathBuf::from("/proj/data/watched.json");
        let unrelated = PathBuf::from("/proj/pages/index.tsx");
        let completed = Arc::new(AtomicBool::new(false));
        let seen: Arc<Mutex<Vec<PathBuf>>> = Arc::new(Mutex::new(Vec::new()));
        let hook: PreTickRefreshHook = {
            let completed = Arc::clone(&completed);
            let seen = Arc::clone(&seen);
            Arc::new(move |paths: Vec<PathBuf>| {
                let completed = Arc::clone(&completed);
                let seen = Arc::clone(&seen);
                Box::pin(async move {
                    // Suspend a few times so returning from the helper
                    // genuinely requires polling this future to the end —
                    // an unawaited (fire-and-forget) call would leave
                    // `completed` false.
                    for _ in 0..3 {
                        tokio::task::yield_now().await;
                    }
                    seen.lock().unwrap().extend(paths);
                    completed.store(true, Ordering::SeqCst);
                    Ok(())
                })
            })
        };
        let config = OrchestratorConfig::new("/proj", vec![PathBuf::from("pages")])
            .with_policy(policy_with_plugin_watch_files([watched.clone()]))
            .with_pre_tick_refresh(hook);

        maybe_pre_tick_refresh(
            &config,
            &[
                (unrelated.clone(), ChangeKind::Modified),
                (watched.clone(), ChangeKind::Modified),
            ],
        )
        .await;

        assert!(
            completed.load(Ordering::SeqCst),
            "the helper must await the hook future to completion before returning"
        );
        assert_eq!(
            *seen.lock().unwrap(),
            vec![unrelated, watched],
            "the hook receives the batch's FULL path set, in batch order — ownership \
             resolution is the refresh fn's job, not the gate's"
        );
    }

    #[tokio::test]
    async fn maybe_pre_tick_refresh_skips_non_matching_batches_and_absent_hook() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let watched = PathBuf::from("/proj/data/watched.json");
        let unrelated = PathBuf::from("/proj/pages/index.tsx");
        let calls = Arc::new(AtomicUsize::new(0));
        let hook: PreTickRefreshHook = {
            let calls = Arc::clone(&calls);
            Arc::new(move |_paths: Vec<PathBuf>| {
                let calls = Arc::clone(&calls);
                Box::pin(async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
            })
        };
        let config = OrchestratorConfig::new("/proj", vec![PathBuf::from("pages")])
            .with_policy(policy_with_plugin_watch_files([watched.clone()]))
            .with_pre_tick_refresh(hook);

        maybe_pre_tick_refresh(&config, &[(unrelated.clone(), ChangeKind::Modified)]).await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "a batch with no watched member must not invoke the hook"
        );

        maybe_pre_tick_refresh(&config, &[(watched.clone(), ChangeKind::Modified)]).await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // No hook configured (the default) — a watched batch is a no-op.
        let hookless = OrchestratorConfig::new("/proj", vec![PathBuf::from("pages")])
            .with_policy(policy_with_plugin_watch_files([watched.clone()]));
        maybe_pre_tick_refresh(&hookless, &[(watched, ChangeKind::Modified)]).await;
    }

    #[tokio::test]
    async fn maybe_pre_tick_refresh_swallows_hook_errors() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let watched = PathBuf::from("/proj/data/watched.json");
        let calls = Arc::new(AtomicUsize::new(0));
        let hook: PreTickRefreshHook = {
            let calls = Arc::clone(&calls);
            Arc::new(move |_paths: Vec<PathBuf>| {
                let calls = Arc::clone(&calls);
                Box::pin(async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Err(anyhow::anyhow!("synthetic refresh failure"))
                })
            })
        };
        let config = OrchestratorConfig::new("/proj", vec![PathBuf::from("pages")])
            .with_policy(policy_with_plugin_watch_files([watched.clone()]))
            .with_pre_tick_refresh(hook);

        // Returning normally IS the assertion — an `Err` must be logged and
        // swallowed, never propagated (the loop would otherwise die and the
        // dev server would stop rebuilding).
        maybe_pre_tick_refresh(&config, &[(watched, ChangeKind::Modified)]).await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    /// Records every pipeline apply as a `"tick"` entry in a shared,
    /// interleaved event log the pre-tick hook also writes to — the
    /// loop-level ordering evidence for the live-loop test below.
    #[derive(Debug, Clone)]
    struct LoggingPipeline {
        log: Arc<Mutex<Vec<&'static str>>>,
    }

    impl AssetPipeline for LoggingPipeline {
        fn apply(&self, _plan: &RebuildPlan, _ctx: &BuildContext) -> Result<BuildOutcome> {
            self.log.lock().unwrap().push("tick");
            Ok(BuildOutcome::default())
        }
    }

    /// Poll `probe` every 10ms until it returns true or `secs` elapse.
    /// Condition-keyed (never a bare settle sleep): the caller's assertion
    /// message names what never became true.
    async fn wait_until(secs: u64, mut probe: impl FnMut() -> bool) -> bool {
        tokio::time::timeout(Duration::from_secs(secs), async {
            loop {
                if probe() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .is_ok()
    }

    /// Spawn [`BuildOrchestrator::run_drain_loop`] (private — accessible
    /// here because `tests` is a descendant module) wired to a
    /// test-owned, synthetic `Change` channel instead of a real
    /// `Watcher`'s own receiver (issue #2253). Dynamic watch registration
    /// uses a no-op registrar here so these control-flow tests perform no
    /// native watcher work. Only the returned `Sender` feeds the loop, so
    /// event delivery is synthetic while the fixture files a caller writes
    /// are still real disk state the tick reads.
    fn spawn_drain_loop<P: AssetPipeline + 'static>(
        orch: BuildOrchestrator<P>,
        ctx: BuildContext,
    ) -> (
        tokio::task::JoinHandle<Result<()>>,
        tokio::sync::mpsc::Sender<Change>,
    ) {
        let (tx, rx) = tokio::sync::mpsc::channel::<Change>(16);
        let handle = tokio::spawn(orch.run_drain_loop(
            ctx,
            None,
            |_: &BuildOutcome| {},
            None::<fn(&BuildOrchestrator<P>, &BuildContext) -> Option<BuildOutcome>>,
            NoopDynamicWatchRegistrar,
            rx,
        ));
        (handle, tx)
    }

    /// The live-loop wiring proof for issue #2169: `run_with_boot`'s drain
    /// loop must AWAIT the pre-tick hook to completion before dispatching
    /// the tick. The unit tests above prove `maybe_pre_tick_refresh`'s own
    /// contract; without this test a helper nobody calls at the right seam
    /// would read as coverage (the #1058/#1581 dead-guard lesson).
    ///
    /// Determinism: the hook suspends on a zero-permit semaphore the TEST
    /// releases. While the hook is suspended the drain loop is suspended
    /// with it (`spawn_blocking` for the tick has not been reached), so a
    /// correctly-wired loop can NEVER log a `"tick"` inside a
    /// refresh-start→refresh-complete window — no timing margin involved.
    /// A fire-and-forget regression dispatches the tick while the gate is
    /// still closed, landing a `"tick"` inside the first window (or before
    /// the first `"refresh-start"`), and fails the scan below.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pre_tick_hook_gates_the_tick_dispatch_in_the_live_loop() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let project_root = root.join("proj");
        std::fs::create_dir_all(project_root.join("pages")).unwrap();
        let ext_dir = root.join("ext");
        std::fs::create_dir_all(&ext_dir).unwrap();
        let watched = ext_dir.join("watched.json");
        std::fs::write(&watched, "v-boot").unwrap();

        let log: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
        let seen: Arc<Mutex<Vec<PathBuf>>> = Arc::new(Mutex::new(Vec::new()));
        let gate = Arc::new(tokio::sync::Semaphore::new(0));

        let hook: PreTickRefreshHook = {
            let log = Arc::clone(&log);
            let seen = Arc::clone(&seen);
            let gate = Arc::clone(&gate);
            Arc::new(move |paths: Vec<PathBuf>| {
                let log = Arc::clone(&log);
                let seen = Arc::clone(&seen);
                let gate = Arc::clone(&gate);
                Box::pin(async move {
                    log.lock().unwrap().push("refresh-start");
                    let _permit = gate.acquire().await.expect("gate never closed");
                    seen.lock().unwrap().extend(paths);
                    log.lock().unwrap().push("refresh-complete");
                    Ok(())
                })
            })
        };

        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new(&project_root, vec![PathBuf::from("pages")])
                .with_policy(policy_with_plugin_watch_files([watched.clone()]))
                .with_debounce(Duration::from_millis(25))
                .with_pre_tick_refresh(hook),
            Arc::new(Mutex::new(DependencyGraph::new())),
            LoggingPipeline {
                log: Arc::clone(&log),
            },
        );
        let dist = tempfile::tempdir().unwrap();
        let (run, tx) = spawn_drain_loop(orch, noop_ctx(dist.path()));

        // Synthetic delivery (issue #2253): the fixture write is still
        // real disk state, but the "the watcher observed it" step is
        // replaced by a direct send on the test-owned channel — no
        // real-watcher round trip to wait out.
        std::fs::write(&watched, "v1").expect("write watched file");
        tx.send(Change::new(watched.clone(), ChangeKind::Modified))
            .await
            .expect("send watched-file change");
        let log_probe = Arc::clone(&log);
        let reached_hook = wait_until(10, move || {
            log_probe.lock().unwrap().contains(&"refresh-start")
        })
        .await;
        assert!(
            reached_hook,
            "the synthetic watched-file change never reached the pre-tick hook within 10s"
        );

        // Open the gate for this and every subsequent hook invocation, then
        // wait for a completed refresh followed by its tick.
        gate.add_permits(1_000_000);
        let log_probe = Arc::clone(&log);
        let done = wait_until(10, move || {
            let log = log_probe.lock().unwrap();
            let first_complete = log.iter().position(|entry| *entry == "refresh-complete");
            match first_complete {
                Some(idx) => log[idx..].contains(&"tick"),
                None => false,
            }
        })
        .await;
        assert!(
            done,
            "after opening the gate, a refresh-complete followed by its tick never appeared"
        );

        let snapshot = log.lock().unwrap().clone();
        // The load-bearing scan: no tick may land while a refresh window is
        // open, and — because the ONLY file ever written in this fixture is
        // the watched one, so every batch must contain it — no tick may
        // precede the first refresh-start either.
        let mut in_window = false;
        let mut seen_first_start = false;
        for entry in &snapshot {
            match *entry {
                "refresh-start" => {
                    in_window = true;
                    seen_first_start = true;
                }
                "refresh-complete" => in_window = false,
                "tick" => {
                    assert!(
                        !in_window,
                        "a tick landed while the pre-tick hook was still suspended — the \
                         loop is not awaiting the hook before dispatch: {snapshot:?}"
                    );
                    assert!(
                        seen_first_start,
                        "a tick landed before the first refresh-start, but every batch in \
                         this fixture contains the watched file: {snapshot:?}"
                    );
                }
                _ => {}
            }
        }
        assert!(
            seen.lock()
                .unwrap()
                .iter()
                .any(|path| path.ends_with("watched.json")),
            "the hook must receive the batch's changed paths"
        );

        run.abort();
        let _ = run.await;
    }

    /// An erroring hook must not kill the drain loop: ticks keep landing
    /// and the hook keeps being consulted on subsequent batches (the store
    /// side of "tick proceeds on last-good memo" is pinned by
    /// `plugin_refresh.rs`'s own forced-failure tests).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pre_tick_hook_error_does_not_kill_the_live_loop() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let project_root = root.join("proj");
        std::fs::create_dir_all(project_root.join("pages")).unwrap();
        let ext_dir = root.join("ext");
        std::fs::create_dir_all(&ext_dir).unwrap();
        let watched = ext_dir.join("watched.json");
        std::fs::write(&watched, "v-boot").unwrap();

        let hook_calls = Arc::new(AtomicUsize::new(0));
        let hook: PreTickRefreshHook = {
            let hook_calls = Arc::clone(&hook_calls);
            Arc::new(move |_paths: Vec<PathBuf>| {
                let hook_calls = Arc::clone(&hook_calls);
                Box::pin(async move {
                    hook_calls.fetch_add(1, Ordering::SeqCst);
                    Err(anyhow::anyhow!("synthetic pre-tick refresh failure"))
                })
            })
        };

        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new(&project_root, vec![PathBuf::from("pages")])
                .with_policy(policy_with_plugin_watch_files([watched.clone()]))
                .with_debounce(Duration::from_millis(25))
                .with_pre_tick_refresh(hook),
            Arc::new(Mutex::new(DependencyGraph::new())),
            pipeline,
        );
        let dist = tempfile::tempdir().unwrap();
        let (run, tx) = spawn_drain_loop(orch, noop_ctx(dist.path()));

        // Two full error rounds, driven one at a time (issue #2253): each
        // synthetic send is awaited into its own drain-loop batch before
        // the next is sent, so a batch never coalesces two rounds into
        // one — hook_calls >= 2 proves the loop survived the first Err
        // and consulted the hook again; applies >= 2 proves the ticks
        // themselves kept dispatching.
        for idx in 1..=2u32 {
            std::fs::write(&watched, format!("v{idx}")).expect("write watched file");
            tx.send(Change::new(watched.clone(), ChangeKind::Modified))
                .await
                .expect("send watched-file change");
            let applies_probe = Arc::clone(&applies);
            let landed = wait_until(5, move || {
                applies_probe.lock().unwrap().len() >= idx as usize
            })
            .await;
            assert!(
                landed,
                "round {idx}: no tick landed after the (erroring) pre-tick hook ran"
            );
        }
        assert!(
            hook_calls.load(Ordering::SeqCst) >= 2 && applies.lock().unwrap().len() >= 2,
            "the loop never reached 2 hook calls + 2 ticks after an erroring hook — an Err is \
             killing the drain loop (hook_calls={}, applies={})",
            hook_calls.load(Ordering::SeqCst),
            applies.lock().unwrap().len(),
        );

        run.abort();
        let _ = run.await;
    }

    /// Batches with no plugin-watch member never consult the hook, even
    /// with a NON-EMPTY registry (an empty registry would make this pass
    /// trivially). Race-free by construction: the watched file is created
    /// before the watcher boots and never touched again, so no batch can
    /// ever legitimately contain it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pre_tick_hook_is_not_consulted_for_non_matching_batches_in_the_live_loop() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let project_root = root.join("proj");
        std::fs::create_dir_all(project_root.join("pages")).unwrap();
        let ext_dir = root.join("ext");
        std::fs::create_dir_all(&ext_dir).unwrap();
        let watched = ext_dir.join("watched.json");
        std::fs::write(&watched, "v-boot").unwrap();

        let hook_calls = Arc::new(AtomicUsize::new(0));
        let hook: PreTickRefreshHook = {
            let hook_calls = Arc::clone(&hook_calls);
            Arc::new(move |_paths: Vec<PathBuf>| {
                let hook_calls = Arc::clone(&hook_calls);
                Box::pin(async move {
                    hook_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
            })
        };

        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new(&project_root, vec![PathBuf::from("pages")])
                .with_policy(policy_with_plugin_watch_files([watched.clone()]))
                .with_debounce(Duration::from_millis(25))
                .with_pre_tick_refresh(hook),
            Arc::new(Mutex::new(DependencyGraph::new())),
            pipeline,
        );
        let dist = tempfile::tempdir().unwrap();
        let (run, tx) = spawn_drain_loop(orch, noop_ctx(dist.path()));

        // A synthetic page-file change (issue #2253) — a boot-watched
        // recursive root with no plugin-watch member, so the batch must
        // never consult the hook even with a NON-EMPTY registry (an
        // empty registry would make this pass trivially).
        let page_path = project_root.join("pages").join("probe-0.tsx");
        std::fs::write(&page_path, "export default () => null;\n").expect("write page file");
        tx.send(Change::new(page_path, ChangeKind::Created))
            .await
            .expect("send page-file change");

        let applies_probe = Arc::clone(&applies);
        let landed = wait_until(10, move || !applies_probe.lock().unwrap().is_empty()).await;
        assert!(
            landed,
            "no tick ever landed for the synthetic page-file batch within 10s"
        );

        assert_eq!(
            hook_calls.load(Ordering::SeqCst),
            0,
            "a batch with no plugin-watch member must never consult the pre-tick hook"
        );

        run.abort();
        let _ = run.await;
    }

    // -----------------------------------------------------------------
    // Watch-intake suppression (issue #2345)
    // -----------------------------------------------------------------

    /// A test stand-in for `zfb_islands::is_zfb_islands_temp_file` — this crate
    /// keeps the predicate opaque, so suppression tests carry a shape-alike
    /// predicate as plain test data.
    fn temp_entry_suppression() -> IntakeSuppressionPredicate {
        Arc::new(|path: &Path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(".zfb-esbuild-entry-") && n.ends_with(".tsx"))
        })
    }

    #[test]
    fn linked_rule_change_refreshes_before_same_batch_is_filtered() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("app");
        let package = root.path().join("lib");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(package.join("package.json"), "{\"name\":\"lib\"}").unwrap();
        let rule = package.join(".gitignore");
        let ignored = package.join("ignored.ts");
        std::fs::write(&rule, "ignored.ts\n").unwrap();
        std::fs::write(&ignored, "export {}\n").unwrap();
        let snapshot =
            crate::bundler::LinkedPackageIgnoreSnapshot::capture(&package, &project).unwrap();
        let registry = crate::policy::RawImportInvalidation::default();
        registry.replace_linked_package_snapshots([snapshot]);
        assert!(registry.linked_package_ignored_and_undeclared(&ignored, false));

        let config = OrchestratorConfig::new(&project, vec![])
            .with_policy(GranularityPolicy::default().with_raw_import_invalidation(registry))
            .with_intake_suppression(Arc::new(|_| false));
        assert!(retain_unsuppressed_changes(
            &config,
            vec![(ignored.clone(), ChangeKind::Modified)]
        )
        .is_empty());
        std::fs::write(&rule, "").unwrap();
        let kept = retain_unsuppressed_changes(
            &config,
            vec![
                (rule, ChangeKind::Modified),
                (ignored.clone(), ChangeKind::Modified),
            ],
        );
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[1].0, ignored);
    }

    #[test]
    fn linked_ancestor_rules_are_watched_without_exempting_ignored_artifacts() {
        #[derive(Default)]
        struct Recorder {
            exact: BTreeSet<PathBuf>,
        }
        impl DynamicWatchRegistrar for Recorder {
            fn watch_additional_files(&mut self, _paths: BTreeSet<PathBuf>) -> Vec<PathBuf> {
                Vec::new()
            }
            fn watch_exact_files(&mut self, paths: BTreeSet<PathBuf>) -> Vec<PathBuf> {
                self.exact.extend(paths);
                Vec::new()
            }
            fn sync_recursive_dir_watches(
                &mut self,
                _desired_roots: BTreeSet<PathBuf>,
                _skip_dir_names: &[String],
            ) -> Vec<PathBuf> {
                Vec::new()
            }
        }

        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap();
        let project = workspace.join("app");
        let package = workspace.join("widget");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(package.join("dist")).unwrap();
        std::fs::create_dir_all(package.join("test-results")).unwrap();
        std::fs::write(
            workspace.join("pnpm-workspace.yaml"),
            "packages:\n  - app\n",
        )
        .unwrap();
        let ancestor_rule = workspace.join(".gitignore");
        std::fs::write(&ancestor_rule, "widget/test-results/\n").unwrap();
        std::fs::write(package.join("package.json"), "{\"name\":\"widget\"}").unwrap();
        let imported = package.join("dist/index.js");
        std::fs::write(&imported, "export {};").unwrap();
        let ignored = package.join("test-results/new.tsx");
        std::fs::write(&ignored, "export {};").unwrap();

        let registry = crate::policy::RawImportInvalidation::default();
        registry.replace_linked_package_snapshots([
            crate::bundler::LinkedPackageIgnoreSnapshot::capture(&package, &project).unwrap(),
        ]);
        registry.replace_ssr_module_deps([imported]);
        registry.replace_css_mirror_roots([package.clone()]);
        let policy = GranularityPolicy::default().with_raw_import_invalidation(registry.clone());
        assert!(registry.linked_package_ignored_and_undeclared(&ignored, false));

        let mut recorder = Recorder::default();
        register_dynamic_dependency_watches(&mut recorder, &project, &policy, &[]);
        assert!(
            recorder.exact.contains(&ancestor_rule),
            "the workspace ancestor rule must have an exact-file watch: {:?}",
            recorder.exact
        );
        assert!(
            !registry.linked_intake_exempt(&ignored, &[]),
            "rule watches must not exempt an ignored grandchild"
        );

        let config = OrchestratorConfig::new(&project, vec![])
            .with_policy(policy)
            .with_intake_suppression(Arc::new(|_| false));
        assert!(retain_unsuppressed_changes(
            &config,
            vec![(ignored.clone(), ChangeKind::Modified)]
        )
        .is_empty());
        std::fs::write(&ancestor_rule, "").unwrap();
        let kept = retain_unsuppressed_changes(
            &config,
            vec![
                (ancestor_rule, ChangeKind::Modified),
                (ignored.clone(), ChangeKind::Modified),
            ],
        );
        assert!(kept.iter().any(|(path, _)| path == &ignored));
    }

    #[test]
    fn linked_intake_keeps_overlapping_and_unknown_kind_events() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("app");
        let package = root.path().join("widget");
        std::fs::create_dir_all(&project).unwrap();
        for dir in ["test-results", "dependency", "extra", "boot", "reconcile"] {
            std::fs::create_dir_all(package.join(dir)).unwrap();
        }
        std::fs::create_dir_all(package.join("dependency/nested")).unwrap();
        std::fs::write(package.join("package.json"), "{\"name\":\"widget\"}").unwrap();
        std::fs::write(
            package.join(".gitignore"),
            "test-results/\ndependency/\nextra/\nboot/\nreconcile/\n",
        )
        .unwrap();
        let files: Vec<_> = [
            "test-results/a.json",
            "dependency/a.json",
            "dependency/b.json",
            "extra/a.json",
            "boot/a.json",
            "reconcile/a.json",
        ]
        .into_iter()
        .map(|name| package.join(name))
        .collect();
        for file in &files {
            std::fs::write(file, "{}\n").unwrap();
        }
        let nested = package.join("dependency/nested/deep.json");
        std::fs::write(&nested, "{}\n").unwrap();
        let registry = crate::policy::RawImportInvalidation::default();
        registry.replace_linked_package_snapshots([
            crate::bundler::LinkedPackageIgnoreSnapshot::capture(&package, &project).unwrap(),
        ]);
        registry.retain_dynamic_watch_parents([files[1].clone()]);
        registry.replace_page_entries([files[5].clone()]);
        let config = OrchestratorConfig::new(&project, vec![PathBuf::from("../widget/boot")])
            .with_extra_watch_paths(vec![package.join("extra")])
            .with_policy(GranularityPolicy::default().with_raw_import_invalidation(registry))
            .with_intake_suppression(Arc::new(|_| false));
        let removed = package.join("test-results/removed.json");
        let ignored_dir = package.join("test-results");
        let batch: Vec<_> = files
            .iter()
            .cloned()
            .chain([nested.clone(), ignored_dir.clone(), removed.clone()])
            .map(|path| (path, ChangeKind::Modified))
            .collect();
        let kept = retain_unsuppressed_changes(&config, batch);
        assert!(!kept.iter().any(|(path, _)| path == &files[0]));
        assert!(
            !kept.iter().any(|(path, _)| path == &nested),
            "a dynamic parent claims direct children, not nested descendants"
        );
        for file in files.iter().skip(1).chain([&ignored_dir, &removed]) {
            assert!(
                kept.iter().any(|(path, _)| path == file),
                "must retain {file:?}"
            );
        }
    }

    /// The over-suppression guard: a mixed batch carrying temp-entry
    /// events of ALL THREE normalized kinds alongside a real
    /// `styles/main.css` change must lose exactly the temp events — and
    /// the surviving change must still plan a CSS rerun.
    #[test]
    fn intake_suppression_mixed_batch_drops_temp_entries_and_keeps_the_real_css_change() {
        let orch = make_orch(CountingPipeline::default());
        let config = OrchestratorConfig::new(
            "/proj",
            vec![PathBuf::from("pages"), PathBuf::from("content")],
        )
        .with_intake_suppression(temp_entry_suppression());

        let main_css = PathBuf::from("/proj/styles/main.css");
        let batch = vec![
            (
                PathBuf::from("/proj/.zfb-esbuild-entry-a1B2c3.tsx"),
                ChangeKind::Created,
            ),
            (
                PathBuf::from("/proj/.zfb-esbuild-entry-a1B2c3.tsx"),
                ChangeKind::Modified,
            ),
            (
                PathBuf::from("/proj/.zfb-esbuild-entry-d4E5f6.tsx"),
                ChangeKind::Removed,
            ),
            (main_css.clone(), ChangeKind::Modified),
        ];

        let filtered = retain_unsuppressed_changes(&config, batch);
        assert_eq!(
            filtered,
            vec![(main_css.clone(), ChangeKind::Modified)],
            "every temp-entry event (Created/Modified/Removed) must be dropped; \
             the real CSS change must survive"
        );

        let plan = orch.plan_for_changes(filtered.into_iter().map(|(path, _)| path));
        assert!(
            plan.rerun_css,
            "the surviving styles/main.css change must still trigger the CSS rerun"
        );
    }

    /// A batch consisting ONLY of temp-entry events filters to empty —
    /// the drain loop's empty-batch skip is what turns this into "no tick
    /// outcome at all" (pinned at the loop level by
    /// `suppressed_only_batches_produce_no_tick_in_the_live_loop`).
    #[test]
    fn intake_suppression_all_temp_batch_filters_to_empty() {
        let config = OrchestratorConfig::new("/proj", vec![PathBuf::from("pages")])
            .with_intake_suppression(temp_entry_suppression());
        let filtered = retain_unsuppressed_changes(
            &config,
            vec![
                (
                    PathBuf::from("/proj/.zfb-esbuild-entry-a1B2c3.tsx"),
                    ChangeKind::Created,
                ),
                (
                    PathBuf::from("/proj/.zfb-esbuild-entry-a1B2c3.tsx"),
                    ChangeKind::Modified,
                ),
                (
                    PathBuf::from("/proj/.zfb-esbuild-entry-a1B2c3.tsx"),
                    ChangeKind::Removed,
                ),
            ],
        );
        assert!(
            filtered.is_empty(),
            "an all-temp batch must filter to empty; got {filtered:?}"
        );
    }

    /// Without a configured predicate the filter is the identity — the
    /// pre-#2345 behavior for every existing consumer.
    #[test]
    fn intake_suppression_absent_is_identity() {
        let config = OrchestratorConfig::new("/proj", vec![PathBuf::from("pages")]);
        let batch = vec![
            (
                PathBuf::from("/proj/.zfb-esbuild-entry-a1B2c3.tsx"),
                ChangeKind::Created,
            ),
            (PathBuf::from("/proj/styles/main.css"), ChangeKind::Modified),
        ];
        assert_eq!(retain_unsuppressed_changes(&config, batch.clone()), batch);
    }

    /// The live-loop wiring proof for issue #2345 (the #1058/#1581
    /// dead-guard lesson: a filter helper nobody calls at the right seam
    /// would read as coverage). Temp-entry events of all three kinds are
    /// sent first; a real `styles/main.css` change follows as the bound —
    /// the channel is FIFO and batches process in order, so by the time
    /// the real change's tick lands, every temp event has already been
    /// consumed. Exactly ONE tick total proves the suppressed-only
    /// batches produced no tick outcome at all (idle quiescence), in
    /// every possible coalescing of the sends into batches.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn suppressed_only_batches_produce_no_tick_in_the_live_loop() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let project_root = root.join("proj");
        std::fs::create_dir_all(project_root.join("pages")).unwrap();
        std::fs::create_dir_all(project_root.join("styles")).unwrap();
        let main_css = project_root.join("styles").join("main.css");
        std::fs::write(&main_css, "body { margin: 0; }\n").unwrap();
        let temp_entry = project_root.join(".zfb-esbuild-entry-a1B2c3.tsx");
        std::fs::write(&temp_entry, "/* synthesised entry */\n").unwrap();

        let pipeline = CountingPipeline::default();
        let applies = pipeline.applies.clone();
        let orch = BuildOrchestrator::new(
            OrchestratorConfig::new(&project_root, vec![PathBuf::from("pages")])
                .with_debounce(Duration::from_millis(25))
                .with_intake_suppression(temp_entry_suppression()),
            Arc::new(Mutex::new(DependencyGraph::new())),
            pipeline,
        );
        let dist = tempfile::tempdir().unwrap();
        let (run, tx) = spawn_drain_loop(orch, noop_ctx(dist.path()));

        // Synthetic delivery (issue #2253): the islands pass's own entry-temp
        // lifecycle as the watcher would report it.
        for kind in [
            ChangeKind::Created,
            ChangeKind::Modified,
            ChangeKind::Removed,
        ] {
            tx.send(Change::new(temp_entry.clone(), kind))
                .await
                .expect("send temp-entry change");
        }
        tx.send(Change::new(main_css.clone(), ChangeKind::Modified))
            .await
            .expect("send real css change");

        let applies_probe = Arc::clone(&applies);
        let landed = wait_until(10, move || {
            applies_probe
                .lock()
                .unwrap()
                .iter()
                .any(|plan| plan.triggers.contains(&main_css))
        })
        .await;
        assert!(
            landed,
            "the real styles/main.css change never produced a tick within 10s"
        );

        let snapshot = applies.lock().unwrap().clone();
        assert_eq!(
            snapshot.len(),
            1,
            "the suppressed-only batches must produce NO tick — only the real \
             css change's single tick may land; got plans: {snapshot:?}"
        );
        assert!(
            snapshot[0].rerun_css,
            "the surviving real css change must still rerun CSS"
        );
        assert!(
            !snapshot[0].triggers.contains(&temp_entry),
            "a suppressed temp-entry path must never appear among tick triggers: {:?}",
            snapshot[0].triggers
        );

        run.abort();
        let _ = run.await;
    }
}

/// Issue #4993 — a failed tick's page selection and entry-runner work reach
/// the next tick through the real orchestrator and [`crate::DevAssetPipeline`].
#[cfg(test)]
mod failed_tick_carry_4993 {
    use super::*;
    use crate::pipeline::{RefreshOutcome, RelDistPath, RenderedPage};
    use crate::DevAssetPipeline;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use zfb_graph::{DepKind, PageDeps};

    fn pid(s: &str) -> PageId {
        PageId::new(PathBuf::from(s))
    }

    fn orch() -> BuildOrchestrator<DevAssetPipeline> {
        orch_with(GranularityPolicy::default())
    }

    fn orch_with(policy: GranularityPolicy) -> BuildOrchestrator<DevAssetPipeline> {
        orch_from(
            OrchestratorConfig::new(
                "/proj",
                vec![PathBuf::from("pages"), PathBuf::from("content")],
            )
            .with_policy(policy),
        )
    }

    fn orch_from(config: OrchestratorConfig) -> BuildOrchestrator<DevAssetPipeline> {
        let mut graph = DependencyGraph::new();
        graph.upsert(PageDeps::new(
            pid("/proj/pages/a.tsx"),
            vec![(
                PathBuf::from("/proj/components/Header.tsx"),
                DepKind::Module,
            )],
        ));
        graph.upsert(PageDeps::new(
            pid("/proj/pages/listing.tsx"),
            vec![(PathBuf::from("/proj/content/post.md"), DepKind::Content)],
        ));
        BuildOrchestrator::new(config, Arc::new(Mutex::new(graph)), DevAssetPipeline::new())
    }

    /// What the context's callbacks were asked to do, and switches that make
    /// each of them fail.
    #[derive(Default)]
    struct Rig {
        rendered: Mutex<Vec<Vec<PageId>>>,
        fan_out_safe: Mutex<Vec<Option<bool>>>,
        islands_runs: AtomicUsize,
        client_runs: AtomicUsize,
        reloads: AtomicUsize,
        render_fails: AtomicBool,
        islands_fail: AtomicBool,
        client_fails: AtomicBool,
        skip_refresh: AtomicBool,
    }

    impl Rig {
        fn ctx(self: &Arc<Self>, dist: &Path) -> BuildContext {
            let render = Arc::clone(self);
            let islands = Arc::clone(self);
            let client = Arc::clone(self);
            let reload = Arc::clone(self);
            BuildContext {
                dist_root: dist.to_path_buf(),
                render_pages: Arc::new(move |pages: &[PageId], narrowing| {
                    if render.render_fails.load(Ordering::SeqCst) {
                        anyhow::bail!("render failed");
                    }
                    render.rendered.lock().unwrap().push(pages.to_vec());
                    render
                        .fan_out_safe
                        .lock()
                        .unwrap()
                        .push(narrowing.map(|n: &crate::ContentNarrowing| n.fan_out_safe));
                    Ok(pages
                        .iter()
                        .map(|page| {
                            let name = page.path().file_stem().unwrap().to_str().unwrap();
                            RenderedPage {
                                page: page.clone(),
                                output_path: RelDistPath::new(format!("{name}/index.html"))
                                    .unwrap(),
                                html: format!("<p>{name}</p>"),
                                content_type: None,
                            }
                        })
                        .collect())
                }),
                run_css: Some(Arc::new(|_| Ok(false))),
                run_islands: Some(Arc::new(move || {
                    islands.islands_runs.fetch_add(1, Ordering::SeqCst);
                    if islands.islands_fail.load(Ordering::SeqCst) {
                        anyhow::bail!("islands failed");
                    }
                    Ok(None)
                })),
                run_client_scripts: Some(Arc::new(move || {
                    client.client_runs.fetch_add(1, Ordering::SeqCst);
                    if client.client_fails.load(Ordering::SeqCst) {
                        anyhow::bail!("client scripts failed");
                    }
                    Ok(false)
                })),
                reload_renderer: Some(Arc::new(move |_| {
                    reload.reloads.fetch_add(1, Ordering::SeqCst);
                    Ok(if reload.skip_refresh.load(Ordering::SeqCst) {
                        RefreshOutcome::Skipped
                    } else {
                        RefreshOutcome::Refreshed {
                            vanished: Vec::new(),
                            changed_sources: Vec::new(),
                        }
                    })
                })),
            }
        }

        fn rendered(&self) -> Vec<Vec<PageId>> {
            self.rendered.lock().unwrap().clone()
        }
    }

    fn modified(path: &str) -> (PathBuf, ChangeKind) {
        (PathBuf::from(path), ChangeKind::Modified)
    }

    const STYLESHEET: &str = "/proj/styles/global.css";

    /// G1 — a page edit whose render fails is rendered by the next tick even
    /// when that tick alone would be a no-op.
    #[test]
    fn a_failed_ticks_selection_is_rendered_by_a_following_noop_tick() {
        let orch = orch();
        let rig = Arc::new(Rig::default());
        let dist = tempfile::tempdir().unwrap();
        let ctx = rig.ctx(dist.path());

        let unrelated = vec![modified("/proj/some-random-thing")];
        assert!(
            orch.tick_with_kinds(unrelated.clone(), &ctx, None)
                .unwrap()
                .is_none(),
            "alone, the unrelated change is a no-op"
        );

        rig.render_fails.store(true, Ordering::SeqCst);
        orch.tick_with_kinds(vec![modified("/proj/pages/a.tsx")], &ctx, None)
            .unwrap_err();
        rig.render_fails.store(false, Ordering::SeqCst);

        orch.tick_with_kinds(unrelated, &ctx, None)
            .unwrap()
            .expect("the carried selection makes the tick apply");
        assert_eq!(rig.rendered(), vec![vec![pid("/proj/pages/a.tsx")]]);
        assert!(dist.path().join("a/index.html").exists());
    }

    /// G1 — a removal's former consumers leave the graph with the removal.
    /// When the tick fails at its islands pass (every change reruns it under
    /// `zfb dev`'s browser-graph refresh), the next tick (a stylesheet edit
    /// whose refresh is `Skipped`) still renders the listing.
    #[test]
    fn a_failed_removal_tick_renders_its_former_consumers_after_a_skipped_refresh() {
        let orch = orch_with(GranularityPolicy::default().with_browser_graph_refresh());
        let rig = Arc::new(Rig::default());
        let dist = tempfile::tempdir().unwrap();
        let ctx = rig.ctx(dist.path());
        let adopted = Arc::new(AtomicUsize::new(0));
        let discover: DiscoveryHook = Arc::new({
            let adopted = Arc::clone(&adopted);
            move |_| {
                let adopted = Arc::clone(&adopted);
                Ok(DiscoveryOutcome {
                    prepared: Some(crate::PreparedRefresh::new(move || {
                        adopted.fetch_add(1, Ordering::SeqCst);
                        Ok(RefreshOutcome::Refreshed {
                            vanished: Vec::new(),
                            changed_sources: Vec::new(),
                        })
                    })),
                    ..DiscoveryOutcome::default()
                })
            }
        });

        rig.islands_fail.store(true, Ordering::SeqCst);
        orch.tick_with_kinds(
            vec![(PathBuf::from("/proj/content/post.md"), ChangeKind::Removed)],
            &ctx,
            Some(&discover),
        )
        .unwrap_err();
        assert_eq!(adopted.load(Ordering::SeqCst), 0, "failed before adoption");
        assert!(rig.rendered().is_empty());

        rig.islands_fail.store(false, Ordering::SeqCst);
        rig.skip_refresh.store(true, Ordering::SeqCst);
        orch.tick_with_kinds(vec![modified(STYLESHEET)], &ctx, None)
            .unwrap()
            .expect("the stylesheet tick applies");
        assert_eq!(
            rig.reloads.load(Ordering::SeqCst),
            1,
            "the carried tick refreshes the renderer"
        );
        assert_eq!(rig.rendered(), vec![vec![pid("/proj/pages/listing.tsx")]]);
    }

    /// G1 — the carried selection includes the route sources a refresh
    /// folded in (#4764), and a selection already written is not carried.
    #[test]
    fn the_effective_selection_is_carried_until_it_is_written() {
        let pipeline = DevAssetPipeline::new();
        let rig = Arc::new(Rig::default());
        let dist = tempfile::tempdir().unwrap();
        let mut ctx = rig.ctx(dist.path());
        ctx.reload_renderer = None;
        let mut plan = RebuildPlan::empty();
        plan.mark_pages(PageSelection::Specific(
            [pid("/proj/pages/a.tsx")].into_iter().collect(),
        ));

        rig.render_fails.store(true, Ordering::SeqCst);
        let returning = crate::PreparedRefresh::new(|| {
            Ok(RefreshOutcome::Refreshed {
                vanished: Vec::new(),
                changed_sources: vec![pid("/proj/pages/returning.tsx")],
            })
        });
        pipeline
            .apply_prepared(&plan, &ctx, Some(returning))
            .unwrap_err();
        let carry = pipeline.take_failed_tick_carry();
        assert_eq!(
            carry.pages,
            std::collections::BTreeSet::from([
                pid("/proj/pages/a.tsx"),
                pid("/proj/pages/returning.tsx")
            ])
        );
        assert!(!carry.ssr_reload_needed, "the refresh was adopted");

        // The pages are written, then the CSS pass fails: only CSS carries.
        rig.render_fails.store(false, Ordering::SeqCst);
        ctx.run_css = Some(Arc::new(|_| anyhow::bail!("css failed")));
        plan.mark_css();
        pipeline.apply(&plan, &ctx).unwrap_err();
        assert!(pipeline.take_failed_tick_carry().is_empty());

        // A redundant render of an already-fresh page writes nothing.
        ctx.run_css = Some(Arc::new(|_| Ok(false)));
        let again = pipeline.apply(&plan, &ctx).unwrap();
        assert_eq!(again.pages_rendered, 1);
        assert!(again.pages_written.is_empty(), "byte-dedup absorbs it");
    }

    /// G2 — a failed discovery carries the tick's islands and client-script
    /// work to the next tick.
    #[test]
    fn a_failed_discovery_carries_the_entry_runners() {
        let orch = orch();
        let rig = Arc::new(Rig::default());
        let dist = tempfile::tempdir().unwrap();
        let ctx = rig.ctx(dist.path());
        let failing: DiscoveryHook = Arc::new(|_| anyhow::bail!("paths() failed"));
        orch.tick_with_kinds(
            vec![
                (PathBuf::from("/proj/pages/new.tsx"), ChangeKind::Created),
                modified("/proj/pages/widget.client.ts"),
            ],
            &ctx,
            Some(&failing),
        )
        .unwrap_err();
        assert_eq!(rig.islands_runs.load(Ordering::SeqCst), 0);
        assert_eq!(rig.client_runs.load(Ordering::SeqCst), 0);

        orch.tick_with_kinds(vec![modified(STYLESHEET)], &ctx, None)
            .unwrap()
            .expect("the stylesheet tick applies");
        assert_eq!(rig.islands_runs.load(Ordering::SeqCst), 1);
        assert_eq!(rig.client_runs.load(Ordering::SeqCst), 1);
        assert_eq!(
            rig.reloads.load(Ordering::SeqCst),
            1,
            "the refresh the failed discovery could not publish is retried"
        );
    }

    /// G2 — each runner reruns until it succeeds: a client-script failure
    /// also leaves the islands pass (never reached) pending, an islands
    /// failure leaves only itself pending, and nothing carries after success.
    #[test]
    fn each_entry_runner_reruns_until_it_succeeds() {
        let orch = orch();
        let rig = Arc::new(Rig::default());
        let dist = tempfile::tempdir().unwrap();
        let ctx = rig.ctx(dist.path());
        let stylesheet = || vec![modified(STYLESHEET)];

        let mut both = RebuildPlan::empty();
        both.mark_client_scripts();
        both.mark_islands();
        rig.client_fails.store(true, Ordering::SeqCst);
        orch.pipeline.apply(&both, &ctx).unwrap_err();
        assert_eq!(rig.islands_runs.load(Ordering::SeqCst), 0);

        rig.client_fails.store(false, Ordering::SeqCst);
        rig.islands_fail.store(true, Ordering::SeqCst);
        orch.tick_with_kinds(stylesheet(), &ctx, None).unwrap_err();
        assert_eq!(rig.client_runs.load(Ordering::SeqCst), 2);
        assert_eq!(rig.islands_runs.load(Ordering::SeqCst), 1);

        rig.islands_fail.store(false, Ordering::SeqCst);
        orch.tick_with_kinds(stylesheet(), &ctx, None)
            .unwrap()
            .unwrap();
        assert_eq!(
            rig.client_runs.load(Ordering::SeqCst),
            2,
            "client scripts succeeded and are not carried"
        );
        assert_eq!(rig.islands_runs.load(Ordering::SeqCst), 2);

        orch.tick_with_kinds(stylesheet(), &ctx, None)
            .unwrap()
            .unwrap();
        assert_eq!(rig.islands_runs.load(Ordering::SeqCst), 2);
        assert!(orch.pipeline.take_failed_tick_carry().is_empty());
    }

    /// #4990 review — while a carried entry pass keeps failing, every tick
    /// fails before its reload point. No tick prepares a bundle it would only
    /// discard; the tick whose entry pass recovers refreshes through the
    /// in-lock reloader, and preparation resumes once nothing is carried.
    ///
    /// #5002: a tick whose own changes re-run every carried runner now does
    /// prepare (a page edit re-runs the islands pass), so the failing ticks
    /// here are stylesheet edits, which re-run neither runner, under the
    /// default policy (the browser-graph refresh marks islands on every
    /// change, so an islands carry always prepares there).
    #[test]
    fn a_pending_entry_runner_carry_prepares_no_bundle() {
        let prepared = Arc::new(AtomicUsize::new(0));
        let adopted = Arc::new(AtomicUsize::new(0));
        let preparer: crate::RendererPreparer = Arc::new({
            let prepared = Arc::clone(&prepared);
            let adopted = Arc::clone(&adopted);
            move |_| {
                prepared.fetch_add(1, Ordering::SeqCst);
                let adopted = Arc::clone(&adopted);
                Some(crate::PreparedRefresh::new(move || {
                    adopted.fetch_add(1, Ordering::SeqCst);
                    Ok(RefreshOutcome::Refreshed {
                        vanished: Vec::new(),
                        changed_sources: Vec::new(),
                    })
                }))
            }
        });
        let orch = orch_from(
            OrchestratorConfig::new(
                "/proj",
                vec![PathBuf::from("pages"), PathBuf::from("content")],
            )
            .with_renderer_preparer(preparer),
        );
        let rig = Arc::new(Rig::default());
        let dist = tempfile::tempdir().unwrap();
        let ctx = rig.ctx(dist.path());
        let page_edit = || vec![modified("/proj/pages/a.tsx")];

        // The first failure cannot be foreseen: its preparation is discarded.
        rig.islands_fail.store(true, Ordering::SeqCst);
        orch.tick_with_kinds(page_edit(), &ctx, None).unwrap_err();
        assert_eq!(prepared.load(Ordering::SeqCst), 1);

        orch.tick_with_kinds(vec![modified(STYLESHEET)], &ctx, None)
            .unwrap_err();
        orch.tick_with_kinds(vec![modified(STYLESHEET)], &ctx, None)
            .unwrap_err();
        assert_eq!(
            prepared.load(Ordering::SeqCst),
            1,
            "a tick carrying a failed entry pass must not prepare a bundle"
        );
        assert_eq!(rig.islands_runs.load(Ordering::SeqCst), 3);
        assert_eq!(adopted.load(Ordering::SeqCst), 0);
        assert_eq!(rig.reloads.load(Ordering::SeqCst), 0);

        rig.islands_fail.store(false, Ordering::SeqCst);
        orch.tick_with_kinds(vec![modified(STYLESHEET)], &ctx, None)
            .unwrap()
            .expect("the recovering tick applies");
        assert_eq!(prepared.load(Ordering::SeqCst), 1);
        assert_eq!(
            rig.reloads.load(Ordering::SeqCst),
            1,
            "the recovering tick refreshes in the lock"
        );
        assert_eq!(rig.rendered(), vec![vec![pid("/proj/pages/a.tsx")]]);

        orch.tick_with_kinds(page_edit(), &ctx, None)
            .unwrap()
            .unwrap();
        assert_eq!(prepared.load(Ordering::SeqCst), 2, "preparation resumes");
        assert_eq!(adopted.load(Ordering::SeqCst), 1);
        assert_eq!(rig.reloads.load(Ordering::SeqCst), 1);
    }

    /// Counts preparations and adoptions of the edit preparer (#5002).
    fn counting_preparer(
        prepared: &Arc<AtomicUsize>,
        adopted: &Arc<AtomicUsize>,
    ) -> crate::RendererPreparer {
        let prepared = Arc::clone(prepared);
        let adopted = Arc::clone(adopted);
        Arc::new(move |_: &RebuildPlan| {
            prepared.fetch_add(1, Ordering::SeqCst);
            let adopted = Arc::clone(&adopted);
            Some(crate::PreparedRefresh::new(move || {
                adopted.fetch_add(1, Ordering::SeqCst);
                Ok(RefreshOutcome::Refreshed {
                    vanished: Vec::new(),
                    changed_sources: Vec::new(),
                })
            }))
        })
    }

    /// A discovery hook that behaves like `zfb dev`'s for every request:
    /// it records the request, honours `defer_refresh` with
    /// `refresh_deferred`, and otherwise returns a prepared refresh whose
    /// adoption is counted.
    fn recording_discovery(
        seen: &Arc<Mutex<Vec<DiscoveryChanges>>>,
        adopted: &Arc<AtomicUsize>,
    ) -> DiscoveryHook {
        let seen = Arc::clone(seen);
        let adopted = Arc::clone(adopted);
        Arc::new(move |changes: &DiscoveryChanges| {
            seen.lock().unwrap().push(changes.clone());
            if changes.defer_refresh {
                return Ok(DiscoveryOutcome {
                    refresh_deferred: true,
                    ..DiscoveryOutcome::default()
                });
            }
            let adopted = Arc::clone(&adopted);
            Ok(DiscoveryOutcome {
                prepared: Some(crate::PreparedRefresh::new(move || {
                    adopted.fetch_add(1, Ordering::SeqCst);
                    Ok(RefreshOutcome::Refreshed {
                        vanished: Vec::new(),
                        changed_sources: Vec::new(),
                    })
                })),
                ..DiscoveryOutcome::default()
            })
        })
    }

    fn with_preparer(
        policy: GranularityPolicy,
        prepared: &Arc<AtomicUsize>,
        adopted: &Arc<AtomicUsize>,
    ) -> BuildOrchestrator<DevAssetPipeline> {
        orch_from(
            OrchestratorConfig::new(
                "/proj",
                vec![PathBuf::from("pages"), PathBuf::from("content")],
            )
            .with_policy(policy)
            .with_renderer_preparer(counting_preparer(prepared, adopted)),
        )
    }

    fn carried(islands: bool, client_scripts: bool) -> crate::FailedTickCarry {
        crate::FailedTickCarry {
            rerun_islands: islands,
            rerun_client_scripts: client_scripts,
            ..crate::FailedTickCarry::default()
        }
    }

    fn created(path: &str) -> (PathBuf, ChangeKind) {
        (PathBuf::from(path), ChangeKind::Created)
    }

    const CLIENT_SCRIPT: &str = "/proj/pages/widget.client.ts";

    /// #5002 — a pending client-script carry and a created path the
    /// classifier does not recognise (a directory): the discovery hook is
    /// told not to prepare, the edit preparer does not run, the tick still
    /// fails at the carried pass, and the carry it leaves keeps the runner
    /// and the deferred refresh. Only the hook would have refreshed for this
    /// path, so `ssr_reload_needed` comes from `refresh_deferred` alone.
    #[test]
    fn a_pending_client_script_carry_defers_discovery_of_a_created_path() {
        let prepared = Arc::new(AtomicUsize::new(0));
        let adopted = Arc::new(AtomicUsize::new(0));
        let orch = with_preparer(GranularityPolicy::default(), &prepared, &adopted);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let discover = recording_discovery(&seen, &adopted);
        let rig = Arc::new(Rig::default());
        let dist = tempfile::tempdir().unwrap();
        let ctx = rig.ctx(dist.path());

        orch.pipeline.defer_failed_tick(carried(true, true));
        rig.client_fails.store(true, Ordering::SeqCst);
        orch.tick_with_kinds(vec![created("/proj/notes/drafts")], &ctx, Some(&discover))
            .unwrap_err();

        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 1);
        assert!(seen[0].defer_refresh, "the hook is told not to prepare");
        assert_eq!(prepared.load(Ordering::SeqCst), 0);
        assert_eq!(adopted.load(Ordering::SeqCst), 0);
        assert_eq!(rig.client_runs.load(Ordering::SeqCst), 1);
        let carry = orch.pipeline.take_failed_tick_carry();
        assert!(
            carry.rerun_client_scripts && carry.rerun_islands,
            "{carry:?}"
        );
        assert!(
            carry.ssr_reload_needed,
            "the deferred refresh is carried until a tick reaches a reload site"
        );
    }

    /// #5002 review — a created page whose discovery was deferred is unknown
    /// to the graph only because no preparation upserted its `Module`
    /// edges. It must not fall back to `PageSelection::All`, which the
    /// failed tick would carry as every page. It still carries the refresh,
    /// and the recovering tick selects the new page from the refresh's
    /// changed route sources. A created content entry keeps the fallback:
    /// that is what selects its aggregate listing, deferred or not.
    #[test]
    fn a_deferred_creation_carries_no_all_selection_for_a_page() {
        let prepared = Arc::new(AtomicUsize::new(0));
        let adopted = Arc::new(AtomicUsize::new(0));
        let orch = with_preparer(GranularityPolicy::default(), &prepared, &adopted);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let discover = recording_discovery(&seen, &adopted);
        let rig = Arc::new(Rig::default());
        let dist = tempfile::tempdir().unwrap();
        let mut ctx = rig.ctx(dist.path());
        let new_page = pid("/proj/pages/new.tsx");

        orch.pipeline.defer_failed_tick(carried(true, true));
        rig.client_fails.store(true, Ordering::SeqCst);
        orch.tick_with_kinds(vec![created("/proj/pages/new.tsx")], &ctx, Some(&discover))
            .unwrap_err();
        assert!(seen.lock().unwrap()[0].defer_refresh);
        let carry = orch.pipeline.take_failed_tick_carry();
        assert!(
            carry.pages.is_empty(),
            "the deferred page must not select every page: {carry:?}"
        );
        assert!(carry.ssr_reload_needed, "{carry:?}");
        assert!(carry.rerun_client_scripts, "{carry:?}");

        // The recovering tick refreshes in the lock; the refresh reports the
        // new route source, and only that page is rendered.
        orch.pipeline.defer_failed_tick(carry);
        rig.client_fails.store(false, Ordering::SeqCst);
        ctx.reload_renderer = Some(Arc::new({
            let rig = Arc::clone(&rig);
            move |_| {
                rig.reloads.fetch_add(1, Ordering::SeqCst);
                Ok(RefreshOutcome::Refreshed {
                    vanished: Vec::new(),
                    changed_sources: vec![pid("/proj/pages/new.tsx")],
                })
            }
        }));
        orch.tick_with_kinds(vec![modified(STYLESHEET)], &ctx, None)
            .unwrap()
            .expect("the recovering tick applies");
        assert_eq!(prepared.load(Ordering::SeqCst), 0);
        assert_eq!(rig.reloads.load(Ordering::SeqCst), 1);
        assert_eq!(rig.rendered(), vec![vec![new_page]]);

        // A created content entry still falls back to every page, so the
        // listing that aggregates its collection is selected.
        let content = with_preparer(GranularityPolicy::default(), &prepared, &adopted);
        content.pipeline.defer_failed_tick(carried(true, true));
        rig.client_fails.store(true, Ordering::SeqCst);
        content
            .tick_with_kinds(vec![created("/proj/content/new.md")], &ctx, Some(&discover))
            .unwrap_err();
        assert!(seen.lock().unwrap()[1].defer_refresh);
        let carry = content.pipeline.take_failed_tick_carry();
        assert!(
            carry.pages.contains(&pid("/proj/pages/listing.tsx")),
            "{carry:?}"
        );
        assert!(carry.ssr_reload_needed, "{carry:?}");
    }

    /// #5002 — a tick whose own changes re-run every carried runner may be
    /// the one that fixes it, so it prepares outside the lock: the edit
    /// preparer for a client-script edit, the discovery hook for a created
    /// page (which re-runs islands), and, under the browser-graph refresh,
    /// any change for an islands-only carry.
    #[test]
    fn a_tick_that_reruns_every_carried_runner_prepares_outside_the_lock() {
        let rig = Arc::new(Rig::default());
        let dist = tempfile::tempdir().unwrap();
        let ctx = rig.ctx(dist.path());

        let prepared = Arc::new(AtomicUsize::new(0));
        let adopted = Arc::new(AtomicUsize::new(0));
        let orch = with_preparer(GranularityPolicy::default(), &prepared, &adopted);
        orch.pipeline.defer_failed_tick(carried(false, true));
        orch.tick_with_kinds(vec![modified(CLIENT_SCRIPT)], &ctx, None)
            .unwrap()
            .expect("the client-script edit applies");
        assert_eq!(prepared.load(Ordering::SeqCst), 1, "the edit preparer runs");
        assert_eq!(adopted.load(Ordering::SeqCst), 1);
        assert_eq!(rig.reloads.load(Ordering::SeqCst), 0, "nothing in the lock");

        let seen = Arc::new(Mutex::new(Vec::new()));
        let discovered = Arc::new(AtomicUsize::new(0));
        let discover = recording_discovery(&seen, &discovered);
        orch.pipeline.defer_failed_tick(carried(true, false));
        orch.tick_with_kinds(vec![created("/proj/pages/new.tsx")], &ctx, Some(&discover))
            .unwrap()
            .expect("the created page applies");
        assert!(!seen.lock().unwrap()[0].defer_refresh);
        assert_eq!(discovered.load(Ordering::SeqCst), 1, "discovery prepared");
        assert_eq!(prepared.load(Ordering::SeqCst), 1);
        assert_eq!(rig.reloads.load(Ordering::SeqCst), 0);

        let browser_prepared = Arc::new(AtomicUsize::new(0));
        let browser = with_preparer(
            GranularityPolicy::default()
                .with_browser_graph_refresh()
                .with_raw_import_invalidation({
                    let published = crate::policy::RawImportInvalidation::default();
                    published.replace_ssr_module_deps([]);
                    published
                }),
            &browser_prepared,
            &adopted,
        );
        browser.pipeline.defer_failed_tick(carried(true, false));
        browser
            .tick_with_kinds(vec![modified("/proj/data/site.json")], &ctx, None)
            .unwrap()
            .expect("the data edit applies");
        assert_eq!(
            browser_prepared.load(Ordering::SeqCst),
            1,
            "every change but a plain stylesheet edit re-runs islands under the browser-graph refresh"
        );

        // #5360 — a plain stylesheet edit does not re-run islands, so the
        // carried islands pass keeps the tick inside the lock.
        browser.pipeline.defer_failed_tick(carried(true, false));
        browser
            .tick_with_kinds(vec![modified(STYLESHEET)], &ctx, None)
            .unwrap()
            .expect("the stylesheet edit applies");
        assert_eq!(browser_prepared.load(Ordering::SeqCst), 1);
    }

    /// #5002 — islands and client scripts both carried (a client-script
    /// failure never reaches the islands pass): a tick that re-runs only one
    /// of them prepares nothing, through either entry point or the hook, and
    /// a tick that recovers refreshes in the lock.
    #[test]
    fn a_tick_that_reruns_one_of_two_carried_runners_prepares_nothing() {
        let prepared = Arc::new(AtomicUsize::new(0));
        let adopted = Arc::new(AtomicUsize::new(0));
        let orch = with_preparer(GranularityPolicy::default(), &prepared, &adopted);
        let rig = Arc::new(Rig::default());
        let dist = tempfile::tempdir().unwrap();
        let ctx = rig.ctx(dist.path());

        // Re-runs client scripts only.
        orch.pipeline.defer_failed_tick(carried(true, true));
        orch.tick_with_kinds(vec![modified(CLIENT_SCRIPT)], &ctx, None)
            .unwrap()
            .expect("the tick applies");
        assert_eq!(prepared.load(Ordering::SeqCst), 0);
        assert_eq!(
            rig.reloads.load(Ordering::SeqCst),
            1,
            "refreshed in the lock"
        );

        // Re-runs islands only (a created script page), through discovery.
        let seen = Arc::new(Mutex::new(Vec::new()));
        let discover = recording_discovery(&seen, &adopted);
        orch.pipeline.defer_failed_tick(carried(true, true));
        orch.tick_with_kinds(vec![created("/proj/pages/new.tsx")], &ctx, Some(&discover))
            .unwrap()
            .expect("the tick applies");
        assert!(seen.lock().unwrap()[0].defer_refresh);
        assert_eq!(prepared.load(Ordering::SeqCst), 0);
        assert_eq!(adopted.load(Ordering::SeqCst), 0);
        assert_eq!(rig.reloads.load(Ordering::SeqCst), 2);

        // The path-only `tick` entry point applies the same rule.
        orch.pipeline.defer_failed_tick(carried(true, true));
        orch.tick(vec![PathBuf::from(CLIENT_SCRIPT)], &ctx)
            .unwrap()
            .expect("the tick applies");
        assert_eq!(prepared.load(Ordering::SeqCst), 0);
        assert_eq!(rig.reloads.load(Ordering::SeqCst), 3);
    }

    /// #5002 — the carry is taken before the discovery hook runs, so a
    /// discovery error must hand it back: the next tick still sees the
    /// carried selection and runner, which this tick's own plan has neither
    /// of.
    #[test]
    fn a_discovery_error_after_the_early_take_keeps_the_carry() {
        let orch = orch();
        let rig = Arc::new(Rig::default());
        let dist = tempfile::tempdir().unwrap();
        let ctx = rig.ctx(dist.path());
        let carried_page = pid("/proj/pages/carried.tsx");
        orch.pipeline.defer_failed_tick(crate::FailedTickCarry {
            pages: [carried_page.clone()].into_iter().collect(),
            rerun_client_scripts: true,
            ..crate::FailedTickCarry::default()
        });
        let failing: DiscoveryHook = Arc::new(|_| anyhow::bail!("paths() failed"));
        orch.tick_with_kinds(vec![created("/proj/pages/new.tsx")], &ctx, Some(&failing))
            .unwrap_err();

        let carry = orch.pipeline.take_failed_tick_carry();
        assert!(carry.pages.contains(&carried_page), "{carry:?}");
        assert!(carry.rerun_client_scripts, "{carry:?}");
        assert!(carry.ssr_reload_needed);
    }

    /// A successful tick carries nothing, so a later no-op stays a no-op.
    #[test]
    fn nothing_is_carried_after_a_successful_tick() {
        let orch = orch();
        let rig = Arc::new(Rig::default());
        let dist = tempfile::tempdir().unwrap();
        let ctx = rig.ctx(dist.path());
        orch.tick_with_kinds(vec![modified("/proj/pages/a.tsx")], &ctx, None)
            .unwrap()
            .unwrap();
        assert!(orch
            .tick_with_kinds(vec![modified("/proj/some-random-thing")], &ctx, None)
            .unwrap()
            .is_none());
        assert_eq!(rig.rendered().len(), 1);
    }

    /// Carried pages are not the edited entry's own routes, so a following
    /// content-only edit must not narrow the eager fan-out (nor take the
    /// content fast path keyed on it).
    #[test]
    fn a_carried_selection_turns_off_fan_out_narrowing() {
        let orch = orch();
        let rig = Arc::new(Rig::default());
        let dist = tempfile::tempdir().unwrap();
        let ctx = rig.ctx(dist.path());
        let content_edit = || vec![modified("/proj/content/post.md")];

        orch.tick_with_kinds(content_edit(), &ctx, None)
            .unwrap()
            .unwrap();
        assert_eq!(rig.fan_out_safe.lock().unwrap().last(), Some(&Some(true)));

        rig.render_fails.store(true, Ordering::SeqCst);
        orch.tick_with_kinds(vec![modified("/proj/pages/a.tsx")], &ctx, None)
            .unwrap_err();
        rig.render_fails.store(false, Ordering::SeqCst);
        orch.tick_with_kinds(content_edit(), &ctx, None)
            .unwrap()
            .unwrap();
        assert_eq!(rig.fan_out_safe.lock().unwrap().last(), Some(&Some(false)));
        assert_eq!(
            rig.rendered().last().unwrap(),
            &vec![pid("/proj/pages/a.tsx"), pid("/proj/pages/listing.tsx")]
        );
    }
}
