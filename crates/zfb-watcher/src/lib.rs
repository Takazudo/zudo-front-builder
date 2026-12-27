//! `zfb-watcher` — dev-mode filesystem watcher for the zfb dev server.
//!
//! Wraps the [`notify`] crate's recommended watcher, normalises its many
//! event kinds into a small [`ChangeKind`] enum, and emits debounced
//! [`Change`] values on a `tokio::sync::mpsc` channel.
//!
//! ## Why this crate exists
//!
//! Editor "save" actions almost never produce a single FS event. Common
//! patterns:
//!
//! - `vim` saves via "write to swap → rename over original" → multiple
//!   `Create`/`Modify`/`Remove` events on the *same* path within ~5ms.
//! - `vscode` and friends emit several `Modify(Metadata)` /
//!   `Modify(Data(Content))` events back-to-back.
//! - Bulk operations like `git checkout` produce hundreds of events at once.
//!
//! Downstream consumers (the dev server's rebuild loop) want **one logical
//! change per path per burst**. So we coalesce events within a short
//! debounce window (default 50ms) and only emit once the path has been
//! quiet for that window.
//!
//! ## Design
//!
//! - One background `notify` watcher thread (started by `notify` itself).
//! - One async debouncer task: receives raw events on an unbounded
//!   `std::sync::mpsc` (sync, because that is what `notify` hands us) and
//!   forwards normalised `Change` values on a `tokio::sync::mpsc`.
//! - Per-path "last seen" timestamp + sleep-until-quiet logic gives us
//!   "burst → one event" semantics with a single small loop.
//! - Watching a non-existent path is allowed: notify rejects it, we log
//!   and move on. (We do NOT poll for re-appearance — the higher-level
//!   dev server is expected to restart the watcher when major project
//!   shape changes happen. Re-appearance of a sub-directory under an
//!   already-watched parent is handled automatically by recursive
//!   watching.)
//!
//! ## Backend selection & poll-backend parity limitations
//!
//! By default the watcher drives notify's platform-recommended backend
//! (FSEvents on macOS, inotify on Linux, ...). [`Watcher::start_with_options`]
//! can select [`WatchBackend::Poll`] instead — notify's [`PollWatcher`],
//! which re-scans the watched roots on a fixed interval. Intended for hosts
//! where the native stream never delivers (issue #1687's dead-FSEvents
//! case). Everything downstream of event delivery — classification,
//! debouncing, dynamic watch registration — is shared between backends;
//! the delivery semantics themselves differ in four documented ways:
//!
//! - **Latency ≈ the poll interval** (production default
//!   [`DEFAULT_POLL_INTERVAL`], 500ms) plus the debounce window, rather
//!   than milliseconds after the OS event.
//! - **A create-then-delete completed within one interval is lost
//!   entirely** — the scan never observes the path, so neither event fires.
//! - **Modification detection is mtime-based at whole-second granularity**
//!   (notify's `PollWatcher` truncates mtimes to seconds, and
//!   `compare_contents` stays at its default `false`): an overwrite that
//!   leaves the file's mtime second unchanged goes undetected until a
//!   later mtime bump.
//! - **A created directory's children each surface as their own `Created`
//!   event** on the next scan. This is an intentional divergence — better
//!   than native, which can report a created directory whose children
//!   never surface as individual events.
//!
//! [`PollWatcher`]: notify::PollWatcher

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use notify::{Event, EventKind, RecursiveMode, Watcher as NotifyWatcher};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tracing::{debug, warn};

mod self_check;
pub use self_check::{check_liveness, LivenessOpts, LivenessOutcome};

/// Default debounce window. Chosen short enough to feel instant in dev
/// (~one frame at 60fps + a bit) but long enough to coalesce typical
/// editor save bursts on Linux/macOS/Windows.
pub const DEFAULT_DEBOUNCE: Duration = Duration::from_millis(50);

/// Default re-scan interval for [`WatchBackend::Poll`]. Chosen as a
/// balance between hot-reload latency (each edit waits up to one interval
/// before it is even observed) and scan cost on large trees. Tests should
/// use a much shorter interval so their condition-keyed waits stay fast.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Which OS-facing `notify` backend a [`Watcher`] drives.
///
/// The choice affects only how raw events are OBSERVED; classification,
/// debouncing, and every dynamic-watch API behave identically on top of
/// either backend. See the module docs ("Backend selection & poll-backend
/// parity limitations") for the delivery-semantics differences of `Poll`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WatchBackend {
    /// notify's platform-recommended backend (FSEvents on macOS, inotify
    /// on Linux, ...). The production default.
    #[default]
    Native,
    /// notify's [`PollWatcher`](notify::PollWatcher): re-scans the watched
    /// roots every `interval`. `compare_contents` is deliberately left at
    /// its default `false` — scans compare mtimes (whole-second
    /// granularity), never file contents.
    Poll {
        /// Re-scan cadence. See [`DEFAULT_POLL_INTERVAL`]. MUST be
        /// non-zero: constructors return an error for `Duration::ZERO`
        /// (notify would accept it and busy-loop its poll thread,
        /// rescanning every watched tree with no pause).
        interval: Duration,
    },
}

impl WatchBackend {
    /// The poll backend at the production-default cadence
    /// ([`DEFAULT_POLL_INTERVAL`]).
    pub fn poll_default() -> Self {
        Self::Poll {
            interval: DEFAULT_POLL_INTERVAL,
        }
    }
}

/// Construction options for [`Watcher::start_with_options`].
///
/// `Default` mirrors [`Watcher::start`]: the default debounce window on
/// the native backend.
#[derive(Debug, Clone)]
pub struct WatchOptions {
    /// Debounce window for coalescing event bursts per path.
    pub debounce: Duration,
    /// Which OS-facing notify backend to drive.
    pub backend: WatchBackend,
    /// Absolute file paths watched through non-recursive parents, even when
    /// absent. Only these files are delivered unless another watch claims a
    /// sibling. Matching static file roots are replaced, never duplicated.
    pub exact_files: Vec<PathBuf>,
}

impl Default for WatchOptions {
    fn default() -> Self {
        Self {
            debounce: DEFAULT_DEBOUNCE,
            backend: WatchBackend::Native,
            exact_files: Vec::new(),
        }
    }
}

impl WatchOptions {
    /// Override the debounce window.
    pub fn with_debounce(mut self, debounce: Duration) -> Self {
        self.debounce = debounce;
        self
    }

    /// Watch exact files through their parents, preserving create/recreate events.
    pub fn with_exact_files(mut self, files: impl IntoIterator<Item = PathBuf>) -> Self {
        self.exact_files = files.into_iter().collect();
        self
    }

    /// Override the watch backend.
    pub fn with_backend(mut self, backend: WatchBackend) -> Self {
        self.backend = backend;
        self
    }
}

/// Normalised filesystem change kind.
///
/// Collapses notify's many `EventKind` variants into the three things
/// downstream rebuild logic actually cares about. Anything we cannot
/// classify is treated as `Modified` — we'd rather rebuild unnecessarily
/// than miss a real change. Pure-read [`notify::event::EventKind::Access`]
/// variants (open, close-after-read) are dropped entirely; see `classify`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Created,
    Modified,
    Removed,
}

/// A debounced filesystem change.
#[derive(Debug, Clone)]
pub struct Change {
    pub path: PathBuf,
    pub kind: ChangeKind,
    /// Timing-only identity of the watcher flush that emitted this change.
    /// Zero means the `ZFB_DEV_TIMING` probe was disabled (or the change was
    /// constructed synthetically by a downstream test).
    #[doc(hidden)]
    pub handoff_batch_id: u64,
    /// Total number of changes emitted by that watcher flush. See
    /// [`Change::handoff_batch_id`].
    #[doc(hidden)]
    pub handoff_batch_size: usize,
}

impl Change {
    /// Construct a change without timing metadata. Production watcher
    /// delivery adds the metadata only while `ZFB_DEV_TIMING` is enabled.
    pub fn new(path: PathBuf, kind: ChangeKind) -> Self {
        Self {
            path,
            kind,
            handoff_batch_id: 0,
            handoff_batch_size: 0,
        }
    }

    fn with_handoff_batch(
        path: PathBuf,
        kind: ChangeKind,
        handoff_batch_id: u64,
        handoff_batch_size: usize,
    ) -> Self {
        Self {
            path,
            kind,
            handoff_batch_id,
            handoff_batch_size,
        }
    }
}

static NEXT_HANDOFF_BATCH_ID: AtomicU64 = AtomicU64::new(1);

/// Match the dev-server timing probes' tolerant boolean gate. Keeping the
/// metadata at zero when disabled makes the watcher handoff probe inert by
/// default, including the normal no-log path.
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

fn next_handoff_batch(size: usize) -> (u64, usize) {
    if size == 0 || !dev_timing_enabled() {
        return (0, 0);
    }
    let batch_id = NEXT_HANDOFF_BATCH_ID.fetch_add(1, AtomicOrdering::Relaxed);
    eprintln!("[zfb-timing] watcher handoff: batch_id={batch_id} batch_size={size}");
    (batch_id, size)
}

/// The watcher handle.
///
/// Holds the underlying `notify` watcher (dropping stops the OS watch)
/// and the JoinHandle for the debouncer task. Dropping the handle sends
/// a graceful shutdown signal to the debouncer so any pending events
/// flush to the receiver before the task exits. Drop detaches the
/// JoinHandle without aborting; the task exits on its own once it
/// sees the shutdown signal or the closed bridge channel.
///
/// Construct via [`Watcher::start`], which returns this handle plus the
/// receiver end of the `Change` channel.
pub struct Watcher {
    // Kept alive: dropping the notify watcher stops the OS-level watch.
    // Wrapped so a dependency-parent registration can never downgrade an
    // active synced recursive root — see `GuardedNotifyWatcher`.
    _notify: GuardedNotifyWatcher,
    // Some(_) until Drop fires the shutdown signal.
    shutdown: Option<oneshot::Sender<()>>,
    // Detached on drop (JoinHandle dropped without abort); the task
    // exits itself after seeing the shutdown signal / closed bridge.
    debouncer: Option<JoinHandle<()>>,
    /// Recursive roots registered at boot. Dynamic file watches below can
    /// skip any parent already covered by one of these roots.
    watched_recursive_roots: BTreeSet<PathBuf>,
    /// Registration-spelling bookkeeping for boot roots (issue #1843): the
    /// exact as-given arg of each boot `notify.watch()` call, in
    /// REGISTRATION ORDER, each with its alias spellings.
    /// `watched_recursive_roots` (the flat alias set) answers COVERAGE
    /// questions; the retirement collateral-repair scan drives its
    /// re-registrations from this list so each boot directory is re-watched
    /// at most once — a per-alias re-watch issued one `watch()` PER
    /// SPELLING for a symlink-aliased root (routine in pnpm workspaces).
    /// Order matters when one physical directory was boot-registered under
    /// several spellings: on inotify the LAST registration controls the
    /// delivered-path spelling, so the repair replays the last-registered
    /// spelling per identity (codex review of #1843).
    boot_root_registrations: Vec<(PathBuf, BTreeSet<PathBuf>)>,
    /// Exact directories registered non-recursively for live dependencies
    /// discovered after boot. Interior-locked and shared with the notify
    /// callback: the recursive-dir event filter exempts these dirs and their
    /// direct children from skip-dir suppression and must observe additions
    /// LIVE — see [`SharedPathSet`].
    watched_dependency_dirs: SharedPathSet,
    /// Registration-spelling bookkeeping for dependency parents (issue
    /// #1843): the exact as-given parent of each `watch_additional_files`
    /// `notify.watch()` call (the `newly_watched` values), mapped to its
    /// alias spellings. Recorded even when [`GuardedNotifyWatcher::watch`]
    /// answers the call without touching the OS watch — that ownership is
    /// still needed for repair after a covering synced root retires. Like
    /// `boot_root_registrations`, this drives the retirement repair scan's
    /// re-registrations; `watched_dependency_dirs` stays the coverage set.
    /// A map (not an ordered list) is sufficient here: registration-time
    /// alias dedupe guarantees one spelling per directory identity, so no
    /// last-spelling-wins ordering question arises.
    dependency_dir_registrations: BTreeMap<PathBuf, BTreeSet<PathBuf>>,
    /// Delivery-time suppression state for the roots owned by
    /// [`Watcher::sync_recursive_dir_watches`], shared with the notify
    /// callback (which drops suppressed paths before the bridge channel).
    recursive_dir_filter: Arc<Mutex<RecursiveDirFilterCore>>,
    /// Recursive directory roots currently registered via
    /// [`Watcher::sync_recursive_dir_watches`] (root as registered → its
    /// alias spellings). Deliberately separate from
    /// `watched_recursive_roots`: boot roots are permanent and unfiltered,
    /// these are reconcilable (replace semantics) and skip-dir-filtered.
    synced_recursive_dirs: BTreeMap<PathBuf, BTreeSet<PathBuf>>,
    /// On-disk identity of each `synced_recursive_dirs` key when it was
    /// last armed. A root deleted and recreated (or swapped in by a rename)
    /// between two syncs keeps its path but not its inode, and inotify's
    /// watch died with the old inode, so a changed identity re-arms it.
    synced_recursive_identities: BTreeMap<PathBuf, Option<DirIdentity>>,
    /// R4 (#5279): every recursive root asked for at start, including the
    /// ones missing then. [`Watcher::refresh_boot_roots`] arms a root that
    /// appears later and re-arms one replaced at its path.
    boot_targets: Vec<PathBuf>,
    /// On-disk identity of each registered boot root when it was armed.
    boot_identities: BTreeMap<PathBuf, Option<DirIdentity>>,
    /// Directories already present when a recursive watch was armed, keyed
    /// by canonical path. Shared with the notify callback (#5383).
    known_dirs: Arc<Mutex<HashMap<PathBuf, DirIdentity>>>,
    /// Files already present when a watch was armed, keyed by canonical
    /// path. Shared with the debouncer so a later `Created` for the same
    /// identity can be rewritten to `Modified` (#5410).
    known_files: Arc<Mutex<HashMap<PathBuf, DirIdentity>>>,
    project_root: PathBuf,
}

/// What a directory watch is bound to beyond its path: `(dev, inode)` on
/// unix, `(volume serial, file index)` on Windows, plus the birth time
/// where the filesystem records one.
///
/// The birth time is part of it because a directory removed and recreated
/// at once routinely gets the same inode number back (observed on ext4).
/// Windows creation time is not enough on its own: NTFS can stamp a
/// replacement directory with the same creation time as the one it
/// replaced, while the file index still changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DirIdentity {
    #[cfg(unix)]
    inode: (u64, u64),
    #[cfg(windows)]
    file_id: (u32, u64),
    created: Option<std::time::SystemTime>,
}

fn dir_identity(path: &Path) -> Option<DirIdentity> {
    let metadata = std::fs::metadata(path).ok()?;
    Some(DirIdentity {
        #[cfg(unix)]
        inode: {
            use std::os::unix::fs::MetadataExt;
            (metadata.dev(), metadata.ino())
        },
        #[cfg(windows)]
        file_id: windows_dir_file_id(path)?,
        created: metadata.created().ok(),
    })
}

/// Volume serial and file index of the directory at `path`. `File::open`
/// cannot open a directory on Windows, so the handle is created with
/// `FILE_FLAG_BACKUP_SEMANTICS`.
#[cfg(windows)]
fn windows_dir_file_id(path: &Path) -> Option<(u32, u64)> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;

    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

    #[repr(C)]
    #[allow(dead_code)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct ByHandleFileInformation {
        file_attributes: u32,
        creation_time: FileTime,
        last_access_time: FileTime,
        last_write_time: FileTime,
        volume_serial_number: u32,
        file_size_high: u32,
        file_size_low: u32,
        number_of_links: u32,
        file_index_high: u32,
        file_index_low: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(
            file: *mut std::ffi::c_void,
            info: *mut ByHandleFileInformation,
        ) -> i32;
    }

    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .ok()?;
    let mut info = ByHandleFileInformation {
        file_attributes: 0,
        creation_time: FileTime { low: 0, high: 0 },
        last_access_time: FileTime { low: 0, high: 0 },
        last_write_time: FileTime { low: 0, high: 0 },
        volume_serial_number: 0,
        file_size_high: 0,
        file_size_low: 0,
        number_of_links: 0,
        file_index_high: 0,
        file_index_low: 0,
    };
    // SAFETY: `file` is a live directory handle and `info` is a correctly
    // sized out-param for `GetFileInformationByHandle`.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
    if ok == 0 {
        None
    } else {
        let index = (u64::from(info.file_index_high) << 32) | u64::from(info.file_index_low);
        Some((info.volume_serial_number, index))
    }
}

fn file_watch_aliases(path: &Path) -> BTreeSet<PathBuf> {
    let mut aliases = BTreeSet::from([path.to_path_buf()]);
    // Resolve the parent so absent/deleted files have stable aliases too.
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        if let Ok(parent) = parent.canonicalize() {
            aliases.insert(parent.join(name));
        }
    }
    aliases
}

fn watch_aliases(path: &Path) -> impl Iterator<Item = PathBuf> {
    let canonical = path.canonicalize().ok();
    std::iter::once(path.to_path_buf()).chain(canonical)
}

/// One spelling-independent key per directory for the retirement repair
/// scan's per-pass dedupe guard. Falls back to the as-given spelling when
/// the path cannot be canonicalized (e.g. it was deleted mid-retirement —
/// the follow-up `watch()` fails and is warned either way).
fn canonical_identity(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Collateral repair after a recursive unwatch of `aliases` (inotify removes
/// every watch entry below the unwatched path, including other
/// registrations'): re-register each surviving synced root, boot root and
/// dependency parent nested under it, once per directory identity, under its
/// registration spelling. Used by retirement and by a replaced root's re-arm.
fn repair_registrations_under(
    notify: &mut GuardedNotifyWatcher,
    aliases: &BTreeSet<PathBuf>,
    surviving: &BTreeMap<PathBuf, BTreeSet<PathBuf>>,
    boot_root_registrations: &[(PathBuf, BTreeSet<PathBuf>)],
    dependency_dir_registrations: &BTreeMap<PathBuf, BTreeSet<PathBuf>>,
    repaired_recursive: &mut BTreeSet<PathBuf>,
    repaired_non_recursive: &mut BTreeSet<PathBuf>,
) {
    let under_retired = |path: &Path| aliases.iter().any(|alias| path.starts_with(alias));
    for (kept_root, kept_aliases) in surviving.iter() {
        if !kept_aliases.iter().any(|kept| under_retired(kept)) {
            continue;
        }
        if !repaired_recursive.insert(canonical_identity(kept_root)) {
            continue;
        }
        if let Err(error) = notify.watch(kept_root, RecursiveMode::Recursive) {
            warn!(
                path = %kept_root.display(), %error,
                "failed to re-register surviving recursive dir root after an unwatch"
            );
        }
    }
    // Reverse registration order so that, when one physical boot
    // directory was registered under several spellings, the LAST
    // registration wins the single re-watch — matching the
    // delivered-path spelling inotify was using before retirement
    // (the backend's wd->path map keeps the most recent spelling).
    for (boot, boot_aliases) in boot_root_registrations.iter().rev() {
        if !boot_aliases.iter().any(|alias| under_retired(alias)) {
            continue;
        }
        if !repaired_recursive.insert(canonical_identity(boot)) {
            continue;
        }
        if let Err(error) = notify.watch(boot, RecursiveMode::Recursive) {
            warn!(
                path = %boot.display(), %error,
                "failed to re-register boot root after an unwatch"
            );
        }
    }
    // Exclude by ALIAS-SET intersection, not literal spelling
    // (issue #1799 review): a dependency dir equal to the retired
    // root under ANY spelling must not resurrect the just-retired
    // root — its dependency coverage was already restored by the
    // downgrade branch above.
    for (dep, dep_aliases) in dependency_dir_registrations.iter() {
        if dep_aliases.iter().any(|alias| aliases.contains(alias)) {
            continue;
        }
        if !dep_aliases.iter().any(|alias| under_retired(alias)) {
            continue;
        }
        let identity = canonical_identity(dep);
        if repaired_recursive.contains(&identity) || !repaired_non_recursive.insert(identity) {
            continue;
        }
        // The guarded watcher no-ops this when `dep` is itself a
        // surviving synced root (already re-registered recursively
        // above), so the repair cannot downgrade one.
        if let Err(error) = notify.watch(dep, RecursiveMode::NonRecursive) {
            warn!(
                path = %dep.display(), %error,
                "failed to re-register dependency-parent watch after an unwatch"
            );
        }
    }
}

fn lock_ignoring_poison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // The critical sections guarded here are trivial set operations; a
    // poisoned lock cannot leave them half-written, so recover the guard
    // rather than panicking the notify callback thread.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Path set shared between the [`Watcher`] handle and the notify-callback
/// event filter.
///
/// Interior-locked so `watch_additional_files` additions are visible to the
/// filter LIVE. A snapshot copied at `sync_recursive_dir_watches` time would
/// leave a stale window in which a dependency parent registered AFTER the
/// last sync loses its skip-dir exemption — suppressing events an existing
/// consumer is entitled to (e.g. a first-party dependency file living inside
/// a sibling package's `dist/`).
#[derive(Clone, Default)]
struct SharedPathSet {
    inner: Arc<Mutex<BTreeSet<PathBuf>>>,
}

impl SharedPathSet {
    fn contains(&self, path: &Path) -> bool {
        lock_ignoring_poison(&self.inner).contains(path)
    }

    fn extend<I: IntoIterator<Item = PathBuf>>(&self, paths: I) {
        lock_ignoring_poison(&self.inner).extend(paths);
    }

    /// Point-in-time copy, used by the retire-time collateral repair scan
    /// (which must not hold the lock while issuing notify calls).
    fn snapshot(&self) -> BTreeSet<PathBuf> {
        lock_ignoring_poison(&self.inner).clone()
    }
}

/// Thin wrapper around the notify watcher that protects active synced
/// recursive roots from being silently downgraded.
///
/// notify backends REPLACE the registration for an exact path on a repeat
/// `watch()` call (Windows stops the previous handle first; see
/// [`GuardedNotifyWatcher::watch`]), so a `watch_additional_files` invocation whose dependency
/// parent IS a currently-synced recursive root would swap that root's
/// registration to non-recursive and strip deep delivery while
/// `synced_recursive_dirs` still records it as recursive. The recursive
/// watch already delivers everything a non-recursive dir watch would (the
/// dir itself plus direct children), so such a call is answered `Ok` without
/// touching the OS watch. Dependency ownership still lands in
/// `watched_dependency_dirs` (the caller's own bookkeeping line), which the
/// retire path later uses to downgrade rather than unwatch — so the
/// dependency consumer's coverage survives the whole lifecycle.
///
/// Everything else passes straight through.
struct GuardedNotifyWatcher {
    // Boxed so one handle type drives whichever backend construction
    // selected (see `WatchBackend`); only the object-safe trait methods
    // `watch`/`unwatch` are ever called. `Send` because the Watcher moves
    // into tokio tasks with the handle.
    inner: Box<dyn NotifyWatcher + Send>,
    /// `true` when `inner` is the poll backend, whose `unwatch` removes
    /// ONLY the exact registered key — never nested registrations the way
    /// inotify's recursive unwatch does. Two retirement paths in
    /// [`Watcher::sync_recursive_dir_watches`] consult this: the
    /// coverage-transfer branch (a transferred root must be unwatched
    /// eagerly there, or its leftover scan entry would keep delivering
    /// after the covering ancestor retires) and the collateral-repair
    /// bypass (a repair `watch()` would REPLACE a surviving nested
    /// registration with a freshly scanned baseline, silently absorbing
    /// its not-yet-delivered events).
    poll_backend: bool,
    filter: Arc<Mutex<RecursiveDirFilterCore>>,
    /// Test-only observability (issue #1843): when armed via
    /// [`Watcher::enable_watch_call_log`], every `(path, recursive)` arg
    /// pair actually forwarded to the OS-level `watch()` is recorded.
    /// Needed because retirement-repair dedupe is not observable at
    /// delivery level on FSEvents: notify's FSEvents backend keys
    /// registrations by canonicalized path and delivers canonical
    /// spellings, so per-alias duplicate watches coalesce invisibly there
    /// (unlike inotify, where the duplicate flips the shared watch
    /// descriptor's delivered-path spelling). `None` (production) records
    /// nothing.
    watch_call_log: Option<Vec<(PathBuf, bool)>>,
}

impl GuardedNotifyWatcher {
    fn watch(&mut self, path: &Path, mode: RecursiveMode) -> notify::Result<()> {
        if matches!(mode, RecursiveMode::NonRecursive) {
            let covered = {
                let filter = lock_ignoring_poison(&self.filter);
                // Ancestry, not exact equality (issue #1799 review): a
                // recursive root covers everything BENEATH it, so a
                // dependency parent nested under an active synced root is
                // already fully delivered. Matching only the root itself
                // let such a path through to a redundant OS watch —
                // duplicate delivery on inotify, plus a spurious
                // `watch-extra registered:` line that the dev e2e tests
                // key their waits on.
                watch_aliases(path).any(|alias| {
                    filter
                        .active_roots
                        .iter()
                        .any(|root| alias.starts_with(root))
                })
            };
            if covered {
                return Ok(());
            }
        }
        if let Some(log) = self.watch_call_log.as_mut() {
            log.push((path.to_path_buf(), matches!(mode, RecursiveMode::Recursive)));
        }
        // notify's Windows backend replaces the HashMap entry for a path
        // without stopping the previous `ReadDirectoryChangesW`. The leaked
        // request keeps the event-handler `Arc` (and the bridge `raw_tx`)
        // alive, so the debouncer's `spawn_blocking` recv never returns and
        // Tokio runtime drop waits forever. Unwatch first so a mode upgrade
        // or repair re-watch stops the old handle. Other backends replace
        // or share the registration in place; unwatching there would drop
        // nested inotify watches or rebuild an FSEvents stream.
        #[cfg(windows)]
        if !self.poll_backend {
            let _ = self.inner.unwatch(path);
        }
        self.inner.watch(path, mode)
    }

    fn unwatch(&mut self, path: &Path) -> notify::Result<()> {
        self.inner.unwatch(path)
    }
}

/// Delivery-time suppression state for roots registered via
/// [`Watcher::sync_recursive_dir_watches`].
///
/// A recursive `notify` registration cannot exclude subdirectories, so
/// skip-directory suppression happens here, on event delivery, inside the
/// notify callback — BEFORE the bridge channel and the debounced output
/// channel, so a skip-dir flood (a cargo build writing into a watched
/// sibling's `target/`, an npm install into its `node_modules/`) never
/// reaches the debouncer at all. Matching is by exact path-component name,
/// which also covers skip directories created AFTER the root was registered.
///
/// ## Safety invariant: delivery stays a superset of the pre-sync watcher
///
/// Suppression may only remove events that EXCLUSIVELY the
/// `sync_recursive_dir_watches` registrations could have produced. Events
/// covered by a boot recursive root, or by a dynamic dependency parent from
/// `watch_additional_files` (the dir itself or a direct child — exactly the
/// delivery a non-recursive dir watch provides), are exempt even when they
/// sit inside a skip directory of an active root: those consumers received
/// their events before this API existed, and silently narrowing their
/// delivery would trade a perf feature for a correctness bug (the
/// `PageSelection::All` trap — aggregate pages depend on over-broad
/// delivery; issue #1583 owns narrowing).
#[derive(Default)]
struct RecursiveDirFilterCore {
    /// Alias spellings (as-given + canonical) of every currently-active
    /// recursive dir root owned by `sync_recursive_dir_watches`.
    active_roots: BTreeSet<PathBuf>,
    /// Caller-supplied skip directory names, matched as exact path
    /// components (`dist` never suppresses `distress`).
    skip_names: BTreeSet<OsString>,
    /// Boot recursive roots (static after start) — exempt from suppression.
    boot_roots: BTreeSet<PathBuf>,
    /// Dependency parents whose delivery is restricted to exact file names.
    /// A broad dependency registration removes its parent from this set.
    exact_file_parents: BTreeSet<PathBuf>,
    exact_files: BTreeSet<PathBuf>,
    /// Alias spellings of roots below which `traversal_names` are not
    /// suppressed even though they are skip names.
    traversal_roots: BTreeSet<PathBuf>,
    traversal_names: BTreeSet<OsString>,
    /// Alias spellings of roots below which no skip name is suppressed
    /// (plugin `watchDirectories` roots, zfb issue #4894: the CSS infra-dir
    /// skip list must not narrow a plugin's own declaration).
    unfiltered_roots: BTreeSet<PathBuf>,
    /// Active root spellings whose own create/remove/rename the notify
    /// callback saw since the last sync: their watch may be bound to a
    /// directory that no longer exists, so the next sync re-arms them.
    replaced_roots: BTreeSet<PathBuf>,
    /// The same for boot roots (R4, #5279): a root renamed away and back
    /// keeps its identity, but inotify stopped delivering for it.
    replaced_boot_roots: BTreeSet<PathBuf>,
    /// Alias spellings of every desired root of the latest sync that is not
    /// an `unfiltered_roots` entry, including roots collapsed under an outer
    /// registration: their skip names still apply below a plugin root.
    filtered_roots: BTreeSet<PathBuf>,
}

impl RecursiveDirFilterCore {
    /// `true` if `path` must not be delivered: it lies inside a skip-named
    /// directory somewhere BELOW an active synced root (any depth, exact
    /// component equality — the root's own name never counts), and no
    /// pre-existing watch consumer (boot root / dependency dir) has a claim
    /// on it. Also drops unclaimed siblings of exact-file parent watches.
    /// See the type docs for the superset invariant.
    fn suppresses(&self, path: &Path, dependency_dirs: &SharedPathSet) -> bool {
        if self.exact_file_parents.is_empty()
            && (self.active_roots.is_empty() || self.skip_names.is_empty())
        {
            return false;
        }
        let boot_claim = self.boot_roots.iter().any(|root| path.starts_with(root));
        let recursive_claim = self.active_roots.iter().any(|root| path.starts_with(root));
        let dependency_claim = (dependency_dirs.contains(path)
            && !self.exact_file_parents.contains(path))
            || path.parent().is_some_and(|parent| {
                dependency_dirs.contains(parent) && !self.exact_file_parents.contains(parent)
            });
        let exact_claim = self.exact_files.contains(path);
        let exact_parent_event = self.exact_file_parents.contains(path)
            || path
                .parent()
                .is_some_and(|parent| self.exact_file_parents.contains(parent));
        if exact_parent_event
            && !exact_claim
            && !boot_claim
            && !recursive_claim
            && !dependency_claim
        {
            return true;
        }
        if self.active_roots.is_empty() || self.skip_names.is_empty() {
            return false;
        }
        // Below a plugin root the innermost declared root decides: a CSS or
        // package root nested under a plugin root keeps its own skip names,
        // and a plugin root nested under a CSS root delivers everything.
        let innermost_unfiltered = self
            .unfiltered_roots
            .iter()
            .filter(|root| path.starts_with(root))
            .map(|root| root.components().count())
            .max();
        let mut innermost_filtered: BTreeSet<PathBuf> = BTreeSet::new();
        if let Some(plugin_depth) = innermost_unfiltered {
            let Some(depth) = self
                .filtered_roots
                .iter()
                .filter(|root| path.starts_with(root))
                .map(|root| root.components().count())
                .max()
                .filter(|depth| *depth > plugin_depth)
            else {
                return false;
            };
            innermost_filtered.extend(
                self.filtered_roots
                    .iter()
                    .filter(|root| path.starts_with(root) && root.components().count() == depth)
                    .cloned(),
            );
        }
        let skip_roots = if innermost_unfiltered.is_some() {
            &innermost_filtered
        } else {
            &self.active_roots
        };
        let inside_skip_dir = skip_roots.iter().any(|root| {
            path.strip_prefix(root).is_ok_and(|rel| {
                let mut parent = root.clone();
                rel.components().any(|component| {
                    let Component::Normal(name) = component else {
                        return false;
                    };
                    let skipped = self.skip_names.contains(name)
                        && !(self.traversal_names.contains(name)
                            && self
                                .traversal_roots
                                .iter()
                                .any(|traversal| parent.starts_with(traversal)));
                    parent.push(name);
                    skipped
                })
            })
        });
        inside_skip_dir && !boot_claim && !dependency_claim && !exact_claim
    }
}

impl Watcher {
    /// Start a watcher rooted at `project_root`, watching every existing
    /// path in `relative_paths` recursively, with the default 50ms debounce.
    ///
    /// Missing paths are skipped with a warn-level log — this is normal
    /// (e.g. `data/` may not exist on a fresh project).
    ///
    /// Returns `(handle, receiver)`. Drop the handle to stop watching.
    pub fn start<P, I, S>(
        project_root: P,
        relative_paths: I,
    ) -> notify::Result<(Self, mpsc::Receiver<Change>)>
    where
        P: AsRef<Path>,
        I: IntoIterator<Item = S>,
        S: AsRef<Path>,
    {
        Self::start_with_debounce(project_root, relative_paths, DEFAULT_DEBOUNCE)
    }

    /// Same as [`Watcher::start`] but with a configurable debounce window
    /// (mainly for tests).
    pub fn start_with_debounce<P, I, S>(
        project_root: P,
        relative_paths: I,
        debounce: Duration,
    ) -> notify::Result<(Self, mpsc::Receiver<Change>)>
    where
        P: AsRef<Path>,
        I: IntoIterator<Item = S>,
        S: AsRef<Path>,
    {
        Self::start_with_extras(
            project_root,
            relative_paths,
            std::iter::empty::<&Path>(),
            debounce,
        )
    }

    /// Variant of [`Watcher::start_with_debounce`] that additionally
    /// registers each path in `extra_absolute_paths` verbatim (no join
    /// against `project_root`).
    ///
    /// Each extra path:
    ///
    /// - MUST be absolute. The caller is responsible for verifying this
    ///   (the config loader does so at parse time; the dev command
    ///   layer canonicalises before reaching this fn). A non-absolute
    ///   path here is a programming error — `notify` will still try to
    ///   watch it relative to the process cwd, but events will be hard
    ///   to interpret downstream.
    /// - is watched recursively.
    /// - skipped-with-warning if it does not exist at boot. The watcher
    ///   does NOT poll for the path appearing later (consistent with
    ///   how the in-tree relative paths are handled — see the
    ///   module-level docs).
    pub fn start_with_extras<P, I, S, J, T>(
        project_root: P,
        relative_paths: I,
        extra_absolute_paths: J,
        debounce: Duration,
    ) -> notify::Result<(Self, mpsc::Receiver<Change>)>
    where
        P: AsRef<Path>,
        I: IntoIterator<Item = S>,
        S: AsRef<Path>,
        J: IntoIterator<Item = T>,
        T: AsRef<Path>,
    {
        Self::start_with_options(
            project_root,
            relative_paths,
            extra_absolute_paths,
            WatchOptions::default().with_debounce(debounce),
        )
    }

    /// Variant of [`Watcher::start_with_extras`] that takes the full
    /// [`WatchOptions`] — the only constructor exposing backend selection
    /// ([`WatchBackend`]). The other constructors delegate here with
    /// [`WatchBackend::Native`].
    pub fn start_with_options<P, I, S, J, T>(
        project_root: P,
        relative_paths: I,
        extra_absolute_paths: J,
        options: WatchOptions,
    ) -> notify::Result<(Self, mpsc::Receiver<Change>)>
    where
        P: AsRef<Path>,
        I: IntoIterator<Item = S>,
        S: AsRef<Path>,
        J: IntoIterator<Item = T>,
        T: AsRef<Path>,
    {
        if let WatchBackend::Poll { interval } = options.backend {
            // notify accepts a zero interval and busy-loops its poll thread
            // (recv_timeout(0) + a full rescan of every watched tree, no
            // pause). Reject it as a configuration error up front.
            if interval.is_zero() {
                return Err(notify::Error::generic(
                    "WatchBackend::Poll interval must be non-zero",
                ));
            }
        }

        let root = project_root.as_ref();

        // notify hands us events on a sync channel from a thread it owns.
        let (raw_tx, raw_rx) = std_mpsc::channel::<notify::Result<Event>>();
        // Shared with the notify callback so `sync_recursive_dir_watches`
        // skip-dir suppression happens on the notify thread, before the
        // bridge channel — see `RecursiveDirFilterCore`. Empty until that
        // API is first called, so the callback is a passthrough at boot.
        let recursive_dir_filter = Arc::new(Mutex::new(RecursiveDirFilterCore::default()));
        let watched_dependency_dirs = SharedPathSet::default();
        // Directories that already existed when a recursive watch was armed.
        // Shared with the notify callback so a Create for one of them can be
        // recognised as a replay or a listing-change misreport (#5383).
        let known_dirs = Arc::new(Mutex::new(HashMap::<PathBuf, DirIdentity>::new()));
        let known_files = Arc::new(Mutex::new(HashMap::<PathBuf, DirIdentity>::new()));
        let filter_for_events = Arc::clone(&recursive_dir_filter);
        let dependency_dirs_for_events = watched_dependency_dirs.clone();
        let known_dirs_for_events = Arc::clone(&known_dirs);
        let event_handler = move |res: notify::Result<Event>| {
            let res = match res {
                Ok(mut evt) => {
                    if !evt.paths.is_empty() {
                        {
                            let mut filter = lock_ignoring_poison(&filter_for_events);
                            if matches!(
                                evt.kind,
                                EventKind::Create(_)
                                    | EventKind::Remove(_)
                                    | EventKind::Modify(notify::event::ModifyKind::Name(_))
                            ) {
                                let replaced: Vec<PathBuf> = evt
                                    .paths
                                    .iter()
                                    .filter(|path| filter.active_roots.contains(*path))
                                    .cloned()
                                    .collect();
                                filter.replaced_roots.extend(replaced);
                                let replaced_boot: Vec<PathBuf> = evt
                                    .paths
                                    .iter()
                                    .filter(|path| filter.boot_roots.contains(*path))
                                    .cloned()
                                    .collect();
                                filter.replaced_boot_roots.extend(replaced_boot);
                            }
                            evt.paths.retain(|path| {
                                !filter.suppresses(path, &dependency_dirs_for_events)
                            });
                        }
                        if is_folder_content_change(&evt.kind) {
                            evt.paths.retain(|path| !path.is_dir());
                        }
                        // Only FSEvents reports an existing folder as a Create
                        // (#5383). Elsewhere a folder moved back into the tree
                        // keeps its identity (on Windows the volume serial,
                        // file index, and creation time) and arrives as a
                        // single Create, which must pass.
                        if cfg!(target_os = "macos") && matches!(evt.kind, EventKind::Create(_)) {
                            evt.paths.retain(|path| {
                                !drop_known_folder_create(path, &known_dirs_for_events)
                            });
                        }
                        if evt.paths.is_empty() {
                            // Every path sat inside a skip directory: drop
                            // the event entirely so a skip-dir storm never
                            // reaches the channel. (A born-pathless event
                            // still passes through above — it is a no-op
                            // downstream either way.)
                            return;
                        }
                    }
                    Ok(evt)
                }
                Err(error) => Err(error),
            };
            // Best-effort send; if the receiver is gone the watcher is
            // shutting down and we should quietly stop pushing.
            let _ = raw_tx.send(res);
        };
        // One shared event-handler closure, whichever backend observes the
        // raw events. No `with_initial_scan` on the poll backend: an
        // initial scan would fire a Create for every pre-existing file at
        // boot, storming the dev server with phantom changes.
        let mut notify_watcher: Box<dyn NotifyWatcher + Send> = match options.backend {
            WatchBackend::Native => Box::new(notify::recommended_watcher(event_handler)?),
            WatchBackend::Poll { interval } => Box::new(notify::PollWatcher::new(
                event_handler,
                notify::Config::default().with_poll_interval(interval),
            )?),
        };
        let exact_files: BTreeSet<PathBuf> = options
            .exact_files
            .iter()
            .flat_map(|path| file_watch_aliases(path))
            .collect();
        let mut watched_recursive_roots = BTreeSet::new();
        let mut boot_root_registrations: Vec<(PathBuf, BTreeSet<PathBuf>)> = Vec::new();

        let mut boot_targets: Vec<PathBuf> = Vec::new();
        let mut boot_identities: BTreeMap<PathBuf, Option<DirIdentity>> = BTreeMap::new();

        for rel in relative_paths {
            let full = root.join(rel.as_ref());
            if !file_watch_aliases(&full).is_disjoint(&exact_files) {
                continue;
            }
            boot_targets.push(full.clone());
            if !full.exists() {
                warn!(path = %full.display(), "watch target missing; skipping");
                continue;
            }
            remember_existing_dirs(&full, &known_dirs);
            remember_existing_files(&full, &known_files, &boot_known_file_walk_skips());
            if let Err(e) = notify_watcher.watch(&full, RecursiveMode::Recursive) {
                warn!(path = %full.display(), error = %e, "failed to watch path");
            } else {
                let aliases: BTreeSet<PathBuf> = watch_aliases(&full).collect();
                watched_recursive_roots.extend(aliases.iter().cloned());
                boot_root_registrations.push((full.clone(), aliases));
                boot_identities.insert(full.clone(), dir_identity(&full));
                debug!(path = %full.display(), "watching");
            }
        }

        // Extra absolute paths — registered as-is, no `project_root.join(...)`.
        // The caller (dev command layer) canonicalises before handing
        // paths in here, so `notify` and downstream classifiers see the
        // same form across boot + every later event.
        for extra in extra_absolute_paths {
            let extra = extra.as_ref();
            if !file_watch_aliases(extra).is_disjoint(&exact_files) {
                continue;
            }
            boot_targets.push(extra.to_path_buf());
            if !extra.exists() {
                warn!(
                    path = %extra.display(),
                    "extra watch target missing at boot; watched once it appears"
                );
                continue;
            }
            remember_existing_dirs(extra, &known_dirs);
            remember_existing_files(extra, &known_files, &boot_known_file_walk_skips());
            if let Err(e) = notify_watcher.watch(extra, RecursiveMode::Recursive) {
                warn!(path = %extra.display(), error = %e, "failed to watch extra path");
            } else {
                let aliases: BTreeSet<PathBuf> = watch_aliases(extra).collect();
                watched_recursive_roots.extend(aliases.iter().cloned());
                boot_root_registrations.push((extra.to_path_buf(), aliases));
                boot_identities.insert(extra.to_path_buf(), dir_identity(extra));
                debug!(path = %extra.display(), "watching extra path");
            }
        }

        // The recursive-dir filter exempts anything under a boot recursive
        // root from skip-dir suppression (see `RecursiveDirFilterCore`); the
        // boot set is final from here on. Events arriving before this line
        // are unaffected: the filter's active-root set is still empty, which
        // short-circuits `suppresses` to false.
        lock_ignoring_poison(&recursive_dir_filter).boot_roots = watched_recursive_roots.clone();

        // Outbound channel: bounded but generous. 256 should comfortably
        // absorb a `git checkout` burst that survived debouncing.
        let (out_tx, out_rx) = mpsc::channel::<Change>(256);

        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let debouncer = tokio::spawn(debouncer_task(
            raw_rx,
            out_tx,
            options.debounce,
            shutdown_rx,
            Arc::clone(&known_files),
        ));

        let mut watcher = Self {
            _notify: GuardedNotifyWatcher {
                inner: notify_watcher,
                poll_backend: matches!(options.backend, WatchBackend::Poll { .. }),
                filter: Arc::clone(&recursive_dir_filter),
                watch_call_log: None,
            },
            shutdown: Some(shutdown_tx),
            debouncer: Some(debouncer),
            watched_recursive_roots,
            boot_root_registrations,
            watched_dependency_dirs,
            dependency_dir_registrations: BTreeMap::new(),
            recursive_dir_filter,
            synced_recursive_dirs: BTreeMap::new(),
            synced_recursive_identities: BTreeMap::new(),
            boot_targets,
            boot_identities,
            known_dirs,
            known_files,
            project_root: root.to_path_buf(),
        };
        watcher.watch_exact_files(options.exact_files);
        watcher.watch_boot_root_anchors();
        Ok((watcher, out_rx))
    }

    /// The path whose own creation, removal or rename tells that `target`
    /// appeared or was replaced: `target` itself when its parent exists,
    /// otherwise its topmost missing ancestor. `None` for the project root,
    /// whose parent is outside the project.
    fn boot_root_anchor(&self, target: &Path) -> Option<PathBuf> {
        let mut anchor = target;
        loop {
            let parent = anchor.parent()?;
            if parent.exists() {
                break;
            }
            anchor = parent;
        }
        (anchor != self.project_root).then(|| anchor.to_path_buf())
    }

    /// Exact-file watches on the parent of each boot root (or of its topmost
    /// missing ancestor), so a root's own create, delete and rename reach
    /// the channel and the next [`Self::refresh_boot_roots`] can act on them.
    fn watch_boot_root_anchors(&mut self) {
        let anchors: BTreeSet<PathBuf> = self
            .boot_targets
            .iter()
            .filter_map(|target| self.boot_root_anchor(target))
            .collect();
        self.watch_file_parents(anchors, true);
    }

    /// The boot roots, whether or not they exist now.
    pub fn boot_root_paths(&self) -> Vec<PathBuf> {
        self.boot_targets.clone()
    }

    /// R4 (#5279): arm each boot root that has appeared since start and
    /// re-arm each one replaced at its path (deleted and recreated, renamed
    /// away and back, a branch switch), which inotify and Windows stop
    /// delivering for. Returns the roots armed by this call; edits made
    /// before the call are not delivered, so the caller re-reads them.
    /// zfb 10.1.0 registered boot roots once and never again.
    pub fn refresh_boot_roots(&mut self) -> Vec<PathBuf> {
        let mut armed = Vec::new();
        let mut rearmed: Vec<(PathBuf, BTreeSet<PathBuf>)> = Vec::new();
        for target in self.boot_targets.clone() {
            let current = dir_identity(&target);
            let registered = self
                .boot_root_registrations
                .iter()
                .any(|(root, _)| *root == target);
            if !registered {
                if current.is_none() {
                    continue;
                }
                remember_existing_dirs(&target, &self.known_dirs);
                remember_existing_files(&target, &self.known_files, &boot_known_file_walk_skips());
                if let Err(error) = self._notify.watch(&target, RecursiveMode::Recursive) {
                    warn!(path = %target.display(), %error, "failed to watch a boot root that appeared");
                    continue;
                }
                let aliases: BTreeSet<PathBuf> = watch_aliases(&target).collect();
                self.watched_recursive_roots.extend(aliases.iter().cloned());
                lock_ignoring_poison(&self.recursive_dir_filter)
                    .boot_roots
                    .extend(aliases.iter().cloned());
                self.boot_root_registrations.push((target.clone(), aliases));
                self.boot_identities.insert(target.clone(), current);
                debug!(path = %target.display(), "watching boot root that appeared");
                armed.push(target);
                continue;
            }
            let armed_identity = self.boot_identities.get(&target).copied().flatten();
            let aliases: BTreeSet<PathBuf> = self
                .boot_root_registrations
                .iter()
                .find(|(root, _)| *root == target)
                .map(|(_, aliases)| aliases.clone())
                .unwrap_or_default();
            let seen_replaced = {
                let filter = lock_ignoring_poison(&self.recursive_dir_filter);
                aliases
                    .iter()
                    .any(|alias| filter.replaced_boot_roots.contains(alias))
            };
            if !self.rearms_replaced_roots() {
                lock_ignoring_poison(&self.recursive_dir_filter)
                    .replaced_boot_roots
                    .retain(|alias| !aliases.contains(alias));
                continue;
            }
            if current.is_none() || (current == armed_identity && !seen_replaced) {
                continue;
            }
            if let Err(error) = self._notify.unwatch(&target) {
                debug!(path = %target.display(), %error, "unwatch before boot root re-arm");
            }
            remember_existing_dirs(&target, &self.known_dirs);
            remember_existing_files(&target, &self.known_files, &boot_known_file_walk_skips());
            match self._notify.watch(&target, RecursiveMode::Recursive) {
                Ok(()) => {
                    debug!(path = %target.display(), "re-armed replaced boot root");
                    // Cleared only now: the old folder's own events could
                    // set the flag again until it was unwatched.
                    lock_ignoring_poison(&self.recursive_dir_filter)
                        .replaced_boot_roots
                        .retain(|alias| !aliases.contains(alias));
                    self.boot_identities.insert(target.clone(), current);
                    rearmed.push((target.clone(), aliases));
                    armed.push(target);
                }
                Err(error) => {
                    warn!(path = %target.display(), %error, "failed to re-arm replaced boot root");
                    self.boot_identities.insert(target.clone(), None);
                }
            }
        }
        if !rearmed.is_empty() && !self._notify.poll_backend {
            // The unwatch also removed registrations nested under the root.
            let mut repaired_recursive: BTreeSet<PathBuf> = rearmed
                .iter()
                .map(|(root, _)| canonical_identity(root))
                .collect();
            let mut repaired_non_recursive = BTreeSet::new();
            let boot_root_registrations: Vec<(PathBuf, BTreeSet<PathBuf>)> = self
                .boot_root_registrations
                .iter()
                .filter(|(root, _)| !rearmed.iter().any(|(armed, _)| armed == root))
                .cloned()
                .collect();
            for (_, aliases) in &rearmed {
                repair_registrations_under(
                    &mut self._notify,
                    aliases,
                    &self.synced_recursive_dirs,
                    &boot_root_registrations,
                    &self.dependency_dir_registrations,
                    &mut repaired_recursive,
                    &mut repaired_non_recursive,
                );
            }
        }
        self.watch_boot_root_anchors();
        armed
    }

    /// Add non-recursive watches for the parent directories of absolute
    /// dependency files discovered after the watcher started, returning the
    /// parent directories NEWLY watched by this call (deduped; empty when
    /// every parent was already covered).
    ///
    /// Watching the parent instead of the file preserves delete/recreate
    /// visibility. Non-recursive mode avoids broadening a root-level
    /// dependency into a recursive watch of the entire project (including
    /// generated output) — and, because a first-party dependency file's
    /// parent is never a `node_modules` directory, it is the `node_modules`-
    /// safe way to follow a workspace-sibling source directory (issue #1678):
    /// the returned directories are exactly the out-of-recursive-root
    /// dependency parents (client-script `?raw`/module-worker sibling targets
    /// among them) that the caller may surface as an observable signal.
    /// Existing boot roots and previously-added parents are deduplicated.
    /// Per-path failures are warned and skipped, matching the boot
    /// registration policy.
    pub fn watch_additional_files<I, P>(&mut self, paths: I) -> Vec<PathBuf>
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        self.watch_file_parents(paths, false)
    }

    /// Add exact-file watches using the existing deduplicated parent channel.
    /// Files may be absent; their parents must exist. Other recursive and broad
    /// dependency claims retain their delivery, including through retirement.
    /// Returns newly watched parents and newly admitted paths under an
    /// existing exact parent, for reconciliation after a dependency read.
    pub fn watch_exact_files<I, P>(&mut self, paths: I) -> Vec<PathBuf>
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        self.watch_file_parents(paths, true)
    }

    fn watch_file_parents<I, P>(&mut self, paths: I, exact: bool) -> Vec<PathBuf>
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        let mut newly_watched = Vec::new();
        for path in paths {
            let path = path.as_ref();
            if !path.is_absolute() {
                warn!(path = %path.display(), "dynamic watch dependency is not absolute; skipping");
                continue;
            }
            let Some(parent) = path.parent() else {
                continue;
            };
            if !parent.exists() {
                warn!(path = %parent.display(), "dynamic watch dependency parent missing; skipping");
                continue;
            }

            // Record only this path. The parent watch is non-recursive, and
            // an exact file whose parent is the project root or an ancestor
            // (tsconfig lookup) would otherwise walk that whole ancestor,
            // including a home directory or a package store.
            remember_existing_file(path, &self.known_files);

            let mut aliases: BTreeSet<PathBuf> = watch_aliases(parent).collect();
            for registered in self.dependency_dir_registrations.values() {
                if !registered.is_disjoint(&aliases) {
                    aliases.extend(registered.iter().cloned());
                }
            }
            // Publish filtering before arming the OS watch. Registration and
            // retirement bookkeeping stays shared with broad dependencies.
            {
                let mut filter = lock_ignoring_poison(&self.recursive_dir_filter);
                if exact {
                    // An already-armed parent suppressed this file until now.
                    // Reconcile just the new name, not the whole project.
                    if filter.exact_file_parents.contains(parent)
                        && !filter.exact_files.contains(path)
                        && filter.suppresses(path, &self.watched_dependency_dirs)
                    {
                        newly_watched.push(path.to_path_buf());
                    }
                    let already_broad = aliases.iter().any(|alias| {
                        self.watched_dependency_dirs.contains(alias)
                            && !filter.exact_file_parents.contains(alias)
                    });
                    if !already_broad {
                        filter.exact_file_parents.extend(aliases.iter().cloned());
                    }
                    filter.exact_files.extend(file_watch_aliases(path));
                } else {
                    for alias in &aliases {
                        filter.exact_file_parents.remove(alias);
                    }
                }
            }
            let recursively_covered = aliases.iter().any(|alias| {
                self.watched_recursive_roots
                    .iter()
                    .any(|root| alias.starts_with(root))
            });
            if recursively_covered
                || aliases
                    .iter()
                    .any(|alias| self.watched_dependency_dirs.contains(alias))
            {
                continue;
            }

            if let Err(error) = self._notify.watch(parent, RecursiveMode::NonRecursive) {
                warn!(path = %parent.display(), %error, "failed to watch dynamic dependency parent");
            } else {
                // Reached even when the guarded watcher answered without an
                // OS-level watch (parent covered by an active synced root):
                // the registration ownership recorded here is what the
                // retirement repair scan later restores.
                self.dependency_dir_registrations
                    .insert(parent.to_path_buf(), aliases.iter().cloned().collect());
                self.watched_dependency_dirs.extend(aliases);
                debug!(path = %parent.display(), "watching dynamic dependency parent");
                newly_watched.push(parent.to_path_buf());
            }
        }
        newly_watched
    }

    /// Reconcile the set of recursively-watched directory roots owned by
    /// this API against `desired_roots`, suppressing delivery of events
    /// under directories whose NAME matches one of `skip_dir_names`. Built
    /// for CSS sibling mirror roots (epic #1799, issue #1801) but knows
    /// nothing about CSS.
    ///
    /// **Replace semantics.** Each call supplies the FULL desired root set
    /// (the consuming registry recomputes it per plan change). Roots present
    /// in a previous call but absent from this one are retired — unwatched
    /// at the OS level, so a root dropped by a plan change stops delivering
    /// (and cannot storm). Roots present in both calls are kept untouched.
    /// Returns the roots genuinely NEWLY watched by this call — the caller's
    /// `watch-extra registered:` timing signal — so a repeat call with the
    /// same set returns empty.
    ///
    /// **Skip names are caller-supplied by design**: the skip list (e.g.
    /// `node_modules`/`dist`/`target`/…) belongs to the zfb command layer,
    /// not to this crate. Names match exact path COMPONENTS at any depth
    /// below a synced root (`dist` never suppresses `distress`; the root's
    /// own name never counts), applied on delivery — so a skip directory
    /// created AFTER registration is suppressed too. The set replaces the
    /// previous call's set wholesale. Suppression can only remove events
    /// that exclusively these registrations produce — boot-root and
    /// dependency-dir traffic is never narrowed (see
    /// `RecursiveDirFilterCore`'s superset invariant).
    ///
    /// Each desired root:
    ///
    /// - MUST be absolute (warned and skipped otherwise, matching
    ///   [`Watcher::watch_additional_files`]).
    /// - Is warned and skipped when missing on disk (the boot registration
    ///   policy); a later call can pick it up once it exists.
    /// - Is deduplicated — never watched again and never reported — when
    ///   covered by a boot recursive root, by another desired root above it
    ///   (overlapping roots collapse to the outermost), or, via canonical
    ///   aliases, by a different spelling of an already-registered root.
    /// - DOES register (and report) when previously watched only
    ///   NON-recursively as a dependency parent: the recursive registration
    ///   upgrades it in place, and retiring it later restores the
    ///   non-recursive watch instead of unwatching, so the
    ///   `watch_additional_files` consumer keeps its direct-children
    ///   coverage (issue #1678) across the whole lifecycle.
    ///
    /// Ordering within a call leaves no window that could leak a skip-dir
    /// storm from a NEW root or lose events from a still-covered subtree:
    /// the filter learns the new roots before they are watched, and new
    /// roots are watched before stale ones are unwatched (overlap, never a
    /// gap). A retired root whose subtree a surviving root spans is not
    /// unwatched at all — its coverage simply transfers.
    ///
    /// Retirement repairs its own collateral: notify's inotify backend
    /// removes every watch entry underneath an unwatched recursive root,
    /// including entries owned by other registrations, so after each real
    /// unwatch any surviving synced root, boot root, or dependency parent
    /// nested under the retired root is re-registered — at most once per
    /// directory, under its original registration spelling (issue #1843;
    /// alias sets answer coverage questions only). (On FSEvents, where
    /// registrations are independent streams, the re-registration is a
    /// redundant stream rebuild — briefly re-entering that stream's startup
    /// dead window — which is the accepted cost of keeping Linux coverage
    /// correct.) The POLL backend skips the repair entirely: its `unwatch`
    /// removes only the exact retired key, so nested registrations survive
    /// intact, and a repair `watch()` there would replace one with a
    /// freshly scanned baseline that silently absorbs its undelivered
    /// events.
    /// Keep `names` deliverable below each of `roots` even when they are
    /// skip names of [`Self::sync_recursive_dir_watches`]. Replace
    /// semantics: the latest call is the whole set.
    pub fn set_recursive_dir_traversals<I, P>(&mut self, roots: I, names: &[&str])
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        let mut filter = lock_ignoring_poison(&self.recursive_dir_filter);
        filter.traversal_roots = roots
            .into_iter()
            .flat_map(|root| watch_aliases(root.as_ref()).collect::<Vec<_>>())
            .collect();
        filter.traversal_names = names.iter().map(OsString::from).collect();
    }

    /// Deliver every event below `roots` even inside skip-named
    /// directories of [`Self::sync_recursive_dir_watches`]. Replace
    /// semantics: the latest call is the whole set.
    pub fn set_recursive_dir_unfiltered_roots<I, P>(&mut self, roots: I)
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        let mut filter = lock_ignoring_poison(&self.recursive_dir_filter);
        filter.unfiltered_roots = roots
            .into_iter()
            .flat_map(|root| watch_aliases(root.as_ref()).collect::<Vec<_>>())
            .collect();
    }

    /// Whether a replaced synced root is re-armed. inotify binds a watch to
    /// an inode and Windows to an open directory handle, so a root replaced
    /// at its path stays unwatched until re-registered. FSEvents (macOS) and
    /// the poll backend watch by path and keep delivering for the
    /// replacement, so re-arming there would only rebuild a stream (and
    /// reopen its startup dead window) for nothing.
    fn rearms_replaced_roots(&self) -> bool {
        !self._notify.poll_backend && !cfg!(target_os = "macos")
    }

    pub fn sync_recursive_dir_watches<I, P, N, S>(
        &mut self,
        desired_roots: I,
        skip_dir_names: N,
    ) -> Vec<PathBuf>
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
        N: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let skip_names: BTreeSet<OsString> = skip_dir_names
            .into_iter()
            .map(|name| OsString::from(name.as_ref()))
            .collect();

        // Validate the desired roots.
        let mut candidates: BTreeSet<PathBuf> = BTreeSet::new();
        for root in desired_roots {
            let root = root.as_ref();
            if !root.is_absolute() {
                warn!(path = %root.display(), "recursive dir root is not absolute; skipping");
                continue;
            }
            if !root.is_dir() {
                warn!(path = %root.display(), "recursive dir root missing or not a directory; skipping");
                continue;
            }
            candidates.insert(root.to_path_buf());
        }

        // Rank candidates by CANONICAL path so ancestors are considered
        // before their descendants across spellings — raw-path order would
        // let a symlinked descendant (`/a-link/sub` canonicalizing under a
        // later `/z-real`) be accepted before the root that covers it,
        // producing a duplicate registration.
        let mut ranked: Vec<(PathBuf, BTreeSet<PathBuf>, PathBuf)> = candidates
            .into_iter()
            .map(|root| {
                let aliases: BTreeSet<PathBuf> = watch_aliases(&root).collect();
                let canonical = root.canonicalize().unwrap_or_else(|_| root.clone());
                (root, aliases, canonical)
            })
            .collect();
        let candidate_aliases: Vec<BTreeSet<PathBuf>> = ranked
            .iter()
            .map(|(_, aliases, _)| aliases.clone())
            .collect();
        ranked.sort_by(|a, b| a.2.cmp(&b.2));

        // Reduce to the target registration plan: drop roots already covered
        // by a boot recursive root or by an accepted target root above them.
        let mut target: Vec<(PathBuf, BTreeSet<PathBuf>)> = Vec::new();
        let mut target_aliases: BTreeSet<PathBuf> = BTreeSet::new();
        for (root, aliases, _canonical) in ranked {
            let boot_covered = aliases.iter().any(|alias| {
                self.watched_recursive_roots
                    .iter()
                    .any(|boot| alias.starts_with(boot))
            });
            if boot_covered {
                continue;
            }
            let covered_by_target = aliases
                .iter()
                .any(|alias| target_aliases.iter().any(|kept| alias.starts_with(kept)));
            if covered_by_target {
                continue;
            }
            target_aliases.extend(aliases.iter().cloned());
            target.push((root, aliases));
        }

        // Filter grows first: a skip-dir flood inside a root that is about
        // to be watched must never reach the channel unfiltered. Retired
        // roots stay in the filter until after they are unwatched below.
        {
            let mut filter = lock_ignoring_poison(&self.recursive_dir_filter);
            filter.skip_names = skip_names;
            filter.active_roots.extend(target_aliases.iter().cloned());
            filter.filtered_roots = candidate_aliases
                .into_iter()
                .filter(|aliases| {
                    !aliases
                        .iter()
                        .any(|alias| filter.unfiltered_roots.contains(alias))
                })
                .flatten()
                .collect();
        }

        // Watch target roots not already registered. Alias intersection
        // makes a re-spelled root (canonical vs. symlinked) a kept root,
        // not a new one.
        let mut newly_watched = Vec::new();
        let mut surviving: BTreeMap<PathBuf, BTreeSet<PathBuf>> = BTreeMap::new();
        let mut rearmed: Vec<(PathBuf, BTreeSet<PathBuf>)> = Vec::new();
        for (root, aliases) in target {
            let kept_key = self
                .synced_recursive_dirs
                .iter()
                .find(|(_, existing)| !existing.is_disjoint(&aliases))
                .map(|(key, _)| key.clone());
            if let Some(key) = kept_key {
                let mut merged = self.synced_recursive_dirs[&key].clone();
                merged.extend(aliases);
                // A kept root whose directory was replaced since it was armed
                // (delete + recreate, `mv new root`, a branch checkout) is
                // still the same path but no longer the watched directory:
                // re-register it and report it as newly watched so the
                // caller reconciles edits made in the unwatched window. See
                // `rearms_replaced_roots` for the backends this applies to.
                let current = dir_identity(&key);
                let armed = self
                    .synced_recursive_identities
                    .get(&key)
                    .copied()
                    .flatten();
                // Peeked, and cleared only once the re-arm has unwatched the
                // old directory: until then its own move/delete events can
                // still arrive and set the flag again.
                let seen_replaced = {
                    let filter = lock_ignoring_poison(&self.recursive_dir_filter);
                    merged
                        .iter()
                        .any(|alias| filter.replaced_roots.contains(alias))
                };
                let clear_replaced = |filter: &Arc<Mutex<RecursiveDirFilterCore>>| {
                    lock_ignoring_poison(filter)
                        .replaced_roots
                        .retain(|alias| !merged.contains(alias));
                };
                if self.rearms_replaced_roots()
                    && current.is_some()
                    && (current != armed || seen_replaced)
                {
                    // Unwatch first: notify keeps the old directory's watch
                    // mapped to this path otherwise (inotify reports the
                    // moved-away directory's edits under the root's name, and
                    // its later deletion tears down the new watch; Windows
                    // keeps the old handle running). An error here is the
                    // benign "already gone" case.
                    if let Err(error) = self._notify.unwatch(&key) {
                        debug!(path = %key.display(), %error, "unwatch before re-arm");
                    }
                    match self._notify.watch(&key, RecursiveMode::Recursive) {
                        Ok(()) => {
                            debug!(path = %key.display(), "re-armed replaced recursive dir root");
                            clear_replaced(&self.recursive_dir_filter);
                            self.synced_recursive_identities
                                .insert(key.clone(), current);
                            newly_watched.push(key.clone());
                        }
                        Err(error) => {
                            // The flag stays set and the identity is forgotten,
                            // so the next sync retries.
                            warn!(path = %key.display(), %error, "failed to re-arm replaced recursive dir root");
                            self.synced_recursive_identities.insert(key.clone(), None);
                        }
                    }
                    // The unwatch also removed every registration nested under
                    // the root; restore them once `surviving` is complete.
                    rearmed.push((key.clone(), merged.clone()));
                } else if !self.rearms_replaced_roots() {
                    clear_replaced(&self.recursive_dir_filter);
                }
                surviving.insert(key, merged);
                continue;
            }
            remember_existing_dirs(&root, &self.known_dirs);
            let skips = {
                let filter = lock_ignoring_poison(&self.recursive_dir_filter);
                synced_known_file_walk_skips(&aliases, &filter)
            };
            remember_existing_files(&root, &self.known_files, &skips);
            match self._notify.watch(&root, RecursiveMode::Recursive) {
                Ok(()) => {
                    debug!(path = %root.display(), "watching recursive dir root");
                    self.synced_recursive_identities
                        .insert(root.clone(), dir_identity(&root));
                    surviving.insert(root.clone(), aliases);
                    newly_watched.push(root);
                }
                Err(error) => {
                    warn!(path = %root.display(), %error, "failed to watch recursive dir root");
                }
            }
        }

        // Shrink the filter to exactly the surviving registrations BEFORE
        // retiring the stale ones: the retire path may re-register a
        // dependency-parent watch for a just-retired root, and the
        // `GuardedNotifyWatcher` would no-op that call while the root still
        // counted as active. The cost is a micro-window in which a dying
        // root's skip-dir events are unfiltered but the root is still
        // watched — at most a handful of stray changes, never a storm (the
        // unwatch lands within this same call).
        let surviving_aliases: BTreeSet<PathBuf> = surviving
            .values()
            .flat_map(|aliases| aliases.iter().cloned())
            .collect();
        {
            let mut filter = lock_ignoring_poison(&self.recursive_dir_filter);
            filter.active_roots = surviving_aliases.clone();
            filter
                .replaced_roots
                .retain(|alias| surviving_aliases.contains(alias));
        }

        // Retire registrations that fell out of the target set — AFTER the
        // new roots are live, so a subtree whose coverage merely moved to a
        // different root never has a watch gap.
        let previous = std::mem::take(&mut self.synced_recursive_dirs);
        let dependency_dirs = self.watched_dependency_dirs.snapshot();
        // Belt-and-braces per-pass guard under the registration-spelling
        // bookkeeping (issue #1843): at most one repair `watch()` per
        // canonical directory identity per pass. Tracked MODE-AWARE — a
        // NonRecursive identity seen first must never suppress a required
        // Recursive registration, while a NonRecursive duplicate of an
        // identity already re-watched recursively IS suppressed (notify
        // replaces the mode for a re-watched path, so letting it through
        // would downgrade the recursive watch).
        let mut repaired_recursive: BTreeSet<PathBuf> = BTreeSet::new();
        let mut repaired_non_recursive: BTreeSet<PathBuf> = BTreeSet::new();
        for (root, aliases) in &rearmed {
            repaired_recursive.insert(canonical_identity(root));
            repair_registrations_under(
                &mut self._notify,
                aliases,
                &surviving,
                &self.boot_root_registrations,
                &self.dependency_dir_registrations,
                &mut repaired_recursive,
                &mut repaired_non_recursive,
            );
        }
        for (root, aliases) in previous {
            if surviving.contains_key(&root) {
                continue;
            }
            let covered_by_surviving = aliases
                .iter()
                .any(|alias| surviving_aliases.iter().any(|kept| alias.starts_with(kept)));
            if covered_by_surviving {
                // Coverage transfer: a surviving root spans this subtree.
                // On the native backends, leave the notify registration
                // alone — its events are still wanted, and on inotify an
                // unwatch here would strip watch descriptors the surviving
                // root's coverage shares. The lingering entry is removed
                // whenever the covering root is itself retired (its
                // recursive unwatch spans this path on inotify).
                //
                // POLL BACKEND EXCEPTION (codex review, sub-issue #2173):
                // PollWatcher registrations are independent per-key scan
                // entries, so the ancestor's later unwatch removes ONLY its
                // own key — the lingering entry would keep scanning and
                // delivering forever, violating the replace semantics.
                // Unwatching the transferred root NOW is precise and safe
                // there: no state is shared between registrations, and the
                // surviving ancestor's own recursive scan keeps covering
                // this subtree.
                if self._notify.poll_backend {
                    if let Err(error) = self._notify.unwatch(&root) {
                        warn!(
                            path = %root.display(), %error,
                            "failed to unwatch coverage-transferred recursive dir root (poll backend)"
                        );
                    }
                }
                continue;
            }
            if let Err(error) = self._notify.unwatch(&root) {
                // Benign cases: the root itself was deleted (often exactly
                // WHY it fell out of the desired set), or a previously
                // retired ANCESTOR root's recursive unwatch already removed
                // this entry on inotify (surfaced as WatchNotFound).
                warn!(path = %root.display(), %error, "failed to unwatch retired recursive dir root");
            }
            if aliases.iter().any(|alias| dependency_dirs.contains(alias)) {
                // This dir doubles as a `watch_additional_files` dependency
                // parent (either upgraded by an earlier sync or claimed while
                // synced). Restore the non-recursive watch the dependency
                // consumer relies on. The unwatch above ran first so notify's
                // per-path mode replacement cannot leave stale recursive
                // descendant entries behind (inotify).
                if let Err(error) = self._notify.watch(&root, RecursiveMode::NonRecursive) {
                    warn!(
                        path = %root.display(), %error,
                        "failed to restore dependency-parent watch for retired recursive dir root"
                    );
                }
                // Feed the per-pass guard so the dependency repair loop
                // below cannot re-watch this identity under another
                // spelling in the same pass.
                repaired_non_recursive.insert(canonical_identity(&root));
            }
            // POLL BACKEND EXCEPTION (codex review, sub-issue #2173):
            // skip the collateral-repair loops below. PollWatcher's
            // unwatch above removed ONLY the exact retired key — nested
            // registrations (surviving synced roots, boot roots,
            // dependency parents) were never touched, so there is no
            // collateral to repair. Worse, a repair `watch()` on the poll
            // backend REPLACES the existing registration with a baseline
            // freshly scanned inside the call, silently absorbing any
            // not-yet-delivered change under the surviving root (event
            // loss in exactly the coverage-narrowing window). The
            // dependency-parent restoration above still runs: it repairs
            // THIS root's own just-removed registration, which the poll
            // backend needs too.
            if self._notify.poll_backend {
                continue;
            }
            // Collateral repair (inotify): unwatching a recursive root
            // removes every notify watch entry beneath it, including entries
            // owned by OTHER registrations. Re-register any surviving synced
            // root, boot root, or dependency parent nested under the retired
            // root — driving each re-watch from its REGISTRATION spelling
            // (the exact arg the original `notify.watch()` call used), never
            // from the per-spelling alias sets, which serve coverage checks
            // only (issue #1843): a per-alias re-watch issued one `watch()`
            // PER SPELLING for a symlink-aliased directory (routine in pnpm
            // workspaces) — on inotify both spellings share one watch
            // descriptor and the last registration flips the delivered-path
            // spelling to the alias; a duplicate registration also invites
            // duplicate delivery under a non-project spelling. On FSEvents
            // these are independent streams the unwatch never touched, so
            // the re-watch is a redundant rebuild — the accepted
            // cross-platform cost (see the method docs).
            repair_registrations_under(
                &mut self._notify,
                &aliases,
                &surviving,
                &self.boot_root_registrations,
                &self.dependency_dir_registrations,
                &mut repaired_recursive,
                &mut repaired_non_recursive,
            );
        }
        self.synced_recursive_identities
            .retain(|root, _| surviving.contains_key(root));
        self.synced_recursive_dirs = surviving;

        newly_watched
    }

    /// Test-only observability (issue #1843): start recording the exact
    /// `(path, recursive)` args forwarded to the OS-level `notify.watch()`.
    /// The retirement-repair dedupe this crate's regression tests pin is
    /// not observable at delivery level on FSEvents — notify's FSEvents
    /// backend keys registrations by canonicalized path and delivers
    /// canonical spellings, so per-alias duplicate watches coalesce
    /// invisibly there — hence this call-level hook. Not part of the
    /// public contract; may change without notice.
    #[doc(hidden)]
    pub fn enable_watch_call_log(&mut self) {
        self._notify.watch_call_log = Some(Vec::new());
    }

    /// Test-only companion to [`Watcher::enable_watch_call_log`]: drain
    /// and return the calls recorded since arming (or the previous drain).
    #[doc(hidden)]
    pub fn take_watch_call_log(&mut self) -> Vec<(PathBuf, bool)> {
        self._notify
            .watch_call_log
            .as_mut()
            .map(std::mem::take)
            .unwrap_or_default()
    }
}

impl Watcher {
    /// Shut down the watcher gracefully and wait for the debouncer task
    /// to finish flushing any pending events.
    ///
    /// This is the preferred shutdown path. It sends the shutdown signal
    /// to the debouncer, waits for the debouncer to flush all pending
    /// events and exit, then returns. The OS-level `notify` watcher is
    /// stopped when the `Watcher` value is dropped at the call-site.
    ///
    /// Callers that cannot await (e.g. in a `Drop` impl) may simply drop
    /// the `Watcher` value instead — the `Drop` impl sends the shutdown
    /// signal as a best-effort fallback, but cannot await the flush.
    ///
    /// This call is **bounded**: the debouncer races every outbound send
    /// against the shutdown signal, so a receiver that has stopped draining a
    /// saturated channel can no longer park the flush forever (issue #1757).
    /// See [`emit_ready_racing_shutdown`] for the post-shutdown drop policy.
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.debouncer.take() {
            // Ignore join errors (task already exited or was cancelled).
            let _ = handle.await;
        }
        // `_notify` is dropped here, stopping the OS-level watch.
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        // Best-effort graceful shutdown: signal the debouncer so it can
        // run its shutdown-flush branch. We deliberately do NOT call
        // `abort()` here — that would race the shutdown signal and
        // cancel the task before it could flush. Instead, we drop the
        // JoinHandle which detaches the task; once shutdown fires (or
        // the bridge channel closes when `_notify` is dropped right
        // after this in field-drop order), the task will flush and exit
        // on its own. If the runtime itself is shutting down, the task
        // will be cancelled by the runtime; that's the unavoidable case
        // where the shutdown flush cannot run.
        //
        // Prefer the async [`Watcher::shutdown`] method over relying on
        // `Drop` — `Drop` cannot await the flush so pending events may
        // be lost when the Tokio runtime is shutting down.
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        // Detach the task by dropping its JoinHandle without aborting.
        // The task will see the shutdown signal (or the closed bridge
        // channel) and flush pending events before exiting.
        let _ = self.debouncer.take();
    }
}

/// Map a notify `EventKind` to our small enum. Unknown / "Any" / "Other"
/// kinds collapse to `Modified` so we never silently drop a real change.
///
/// Returns `None` for pure-read access events (open, close-after-read) that
/// carry no mutation signal. On Linux inotify the [`notify`] crate maps
/// `IN_OPEN` and `IN_CLOSE_NOWRITE` to [`EventKind::Access`] variants; if we
/// treated those as `Modified`, every file read inside a tick would schedule
/// another tick — an infinite churn loop that also poisons B3 content-edit
/// narrowing by flooding `changed_content` with unrelated files (issue #B4).
///
/// `Access(Close(Write))` (inotify `IN_CLOSE_WRITE`) IS a write-completion
/// event and is therefore kept as `Modified`.  Every other `Access` variant
/// (Open, Close(Read), Read, Any, Other) is a pure-read; we drop them.
fn classify(kind: &EventKind) -> Option<ChangeKind> {
    use notify::event::{AccessKind, AccessMode};
    match kind {
        EventKind::Create(_) => Some(ChangeKind::Created),
        EventKind::Remove(_) => Some(ChangeKind::Removed),
        EventKind::Modify(_) | EventKind::Any | EventKind::Other => Some(ChangeKind::Modified),
        // Write-close = a mutation completed; treat like Modify.
        EventKind::Access(AccessKind::Close(AccessMode::Write)) => Some(ChangeKind::Modified),
        // Pure-read accesses: open, close-after-read, raw read, etc.
        // Drop them to prevent the inotify Access→tick churn loop.
        EventKind::Access(_) => None,
    }
}

/// #5299: an event kind that, on a folder, only says its contents or
/// metadata changed. Windows reports a folder as modified whenever a file
/// in it is written, and the poll backend when its mtime moves; the files'
/// own events carry the change, so the folder's is dropped while the path
/// is a folder. A rename (`Modify(Name)`) is kept: a folder renamed into a
/// watched folder arrives that way and must still be discovered. A folder
/// that vanished or was replaced by a file is no longer a folder, so its
/// event still passes.
///
/// macOS FSEvents does not use those Modify kinds for the same facts.
/// It reports `Create(Folder)` for a directory that already existed:
/// once for the tree created immediately before the stream started, and
/// again when a file is added to or removed from that directory. Those
/// Creates are dropped by `drop_known_folder_create` when the path is
/// still the same directory; a rename stays `Modify(Name)` and a folder
/// that has already disappeared is no longer a directory, so both still
/// pass.
fn is_folder_content_change(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::Modify(
            notify::event::ModifyKind::Any
                | notify::event::ModifyKind::Data(_)
                | notify::event::ModifyKind::Metadata(_)
                | notify::event::ModifyKind::Other
        )
    )
}

/// Record every directory under `root`, including `root` itself, so a
/// later `Create` for one of those identities can be dropped. Symlinks
/// are not followed: the watch does not descend through them either.
fn remember_existing_dirs(root: &Path, known: &Mutex<HashMap<PathBuf, DirIdentity>>) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let key = canonical_identity(&dir);
        if let Some(identity) = dir_identity(&dir) {
            lock_ignoring_poison(known).insert(key, identity);
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() && !file_type.is_symlink() {
                stack.push(entry.path());
            }
        }
    }
}

/// Record one existing file so a later `Created` for the same identity
/// can be rewritten to `Modified`. Directories are ignored.
fn remember_existing_file(path: &Path, known: &Mutex<HashMap<PathBuf, DirIdentity>>) {
    if let Some(identity) = file_identity(path) {
        lock_ignoring_poison(known).insert(canonical_identity(path), identity);
    }
}

/// Directory names a boot-root identity walk never enters. `node_modules`
/// is restart-only and `.git` is not project source; walking either at
/// watch arming can stall `zfb dev`.
const KNOWN_FILE_WALK_ALWAYS_SKIP: &[&str] = &["node_modules", ".git"];

fn boot_known_file_walk_skips() -> BTreeSet<OsString> {
    KNOWN_FILE_WALK_ALWAYS_SKIP
        .iter()
        .map(OsString::from)
        .collect()
}

/// Skip names for a synced recursive root's identity walk. Filtered CSS
/// sibling roots also skip the watcher's skip-dir names. Package roots
/// keep their traversal names (`dist`, `node_modules`) live, and plugin
/// `watchDirectories` roots keep every subdirectory live, matching event
/// delivery. `node_modules` and `.git` stay skipped even then: recording
/// those trees is what made boot walk a package store.
fn synced_known_file_walk_skips(
    aliases: &BTreeSet<PathBuf>,
    filter: &RecursiveDirFilterCore,
) -> BTreeSet<OsString> {
    let mut skips = boot_known_file_walk_skips();
    let unfiltered = aliases
        .iter()
        .any(|alias| filter.unfiltered_roots.contains(alias));
    if unfiltered {
        return skips;
    }
    let traversal = aliases
        .iter()
        .any(|alias| filter.traversal_roots.contains(alias));
    for name in &filter.skip_names {
        if traversal && filter.traversal_names.contains(name) && name != "node_modules" {
            continue;
        }
        skips.insert(name.clone());
    }
    skips
}

/// Record every file under `root`, including `root` itself when it is a
/// file, so a later `Created` for one of those identities can be rewritten
/// to `Modified`. Used for recursive watch roots only: a non-recursive
/// parent watch must call [`remember_existing_file`] instead, because this
/// walk follows every subdirectory. Symlink directories are not followed:
/// the watch does not descend through them either. Directories named in
/// `skip_names` are not entered.
fn remember_existing_files(
    root: &Path,
    known: &Mutex<HashMap<PathBuf, DirIdentity>>,
    skip_names: &BTreeSet<OsString>,
) {
    if file_identity(root).is_some() {
        remember_existing_file(root, known);
        return;
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() && !file_type.is_symlink() {
                if skip_names.contains(&entry.file_name()) {
                    continue;
                }
                stack.push(entry.path());
            } else if file_type.is_file() || file_type.is_symlink() {
                remember_existing_file(&entry.path(), known);
            }
        }
    }
}

/// Identity of the file at `path`. Directories return `None` so a folder
/// Create is left to the #5383 filter. Reuses [`dir_identity`]: the unix
/// inode pair and Windows file index identify a file the same way.
fn file_identity(path: &Path) -> Option<DirIdentity> {
    if !path.is_file() {
        return None;
    }
    dir_identity(path)
}

fn forget_known_file(path: &Path, known: &Mutex<HashMap<PathBuf, DirIdentity>>) {
    let mut known = lock_ignoring_poison(known);
    known.remove(&canonical_identity(path));
    known.remove(path);
}

/// #5410: FSEvents sets `ItemCreated` on an in-place overwrite of a file
/// that already existed, and notify maps that flag to `Create(File)`.
/// `merge_kind` then keeps `Created` when the following `Modify` lands in
/// the same debounce window. A `Created` whose on-disk identity matches a
/// file we already knew is that overwrite, not a new path, so emit
/// `Modified`. A new file, or a delete-and-recreate that got a new
/// identity, stays `Created`. Directories are left unchanged.
fn rewrite_known_file_created(
    path: &Path,
    kind: ChangeKind,
    known: &Mutex<HashMap<PathBuf, DirIdentity>>,
) -> ChangeKind {
    match kind {
        ChangeKind::Removed => {
            forget_known_file(path, known);
            ChangeKind::Removed
        }
        ChangeKind::Created | ChangeKind::Modified => {
            let Some(identity) = file_identity(path) else {
                return kind;
            };
            let key = canonical_identity(path);
            let mut known = lock_ignoring_poison(known);
            let rewritten = if kind == ChangeKind::Created {
                match known.get(&key) {
                    Some(previous) if *previous == identity => ChangeKind::Modified,
                    _ => ChangeKind::Created,
                }
            } else {
                kind
            };
            known.insert(key, identity);
            rewritten
        }
    }
}

/// Flush-time kind: existence reconciliation (#823 / #1058), then the
/// known-file `Created` rewrite (#5410).
fn resolve_flush_kind(
    path: &Path,
    kind: ChangeKind,
    known_files: &Mutex<HashMap<PathBuf, DirIdentity>>,
) -> ChangeKind {
    rewrite_known_file_created(path, resolve_emit_kind(path, kind), known_files)
}

/// #5383: drop a `Create` whose path is still the same directory we
/// already knew. FSEvents uses that shape for a pre-watch tree and for a
/// listing change; the files' own events carry the listing change, and a
/// folder created after the watch was armed is absent from `known` (or
/// has a new identity) so its Create is kept and recorded. A Create whose
/// path is no longer a directory is kept: rename and delete still need it.
fn drop_known_folder_create(path: &Path, known: &Mutex<HashMap<PathBuf, DirIdentity>>) -> bool {
    if !path.is_dir() {
        return false;
    }
    let Some(identity) = dir_identity(path) else {
        return false;
    };
    let key = canonical_identity(path);
    let mut known = lock_ignoring_poison(known);
    match known.get(&key) {
        Some(previous) if *previous == identity => true,
        _ => {
            known.insert(key, identity);
            false
        }
    }
}

/// Per-path pending state used by the debouncer.
struct Pending {
    kind: ChangeKind,
    last_seen: Instant,
}

/// Merge an incoming [`ChangeKind`] with whatever kind is already pending
/// for the same path within the debounce window.
///
/// Truth table (rows = pending, cols = incoming):
///
/// | pending \ incoming | Created | Modified | Removed |
/// |--------------------|---------|----------|---------|
/// | None               | Created | Modified | Removed |
/// | Created            | Created | Created  | Removed |
/// | Modified           | Created | Modified | Removed |
/// | Removed            | Created | Modified | Removed |
///
/// Rules:
///   - An incoming `Removed` always wins: the file is gone, so any preceding
///     Create/Modify is moot.
///   - `Created` followed by `Modified` stays `Created`: on macOS FSEvents
///     (and some Linux inotify setups) `fs::write` to a brand-new path fires
///     Create then one or more Modify events within the window. Collapsing to
///     `Modified` would drop the `Created` signal the watch-ADD discovery hook
///     relies on (`tick_with_kinds` only calls the hook for `Created`).
///   - A pending `Removed` followed by `Created`/`Modified` takes the incoming
///     kind: git's restore path (`git checkout --`, `git pull`, `git stash
///     pop`) unlinks then recreates a tracked file, so a Remove immediately
///     followed by a Create/Modify on the same path must surface as a real
///     change — NOT a stale `Removed` that `tick_with_kinds` would treat as a
///     deletion and skip from rebuild planning (issue #823). `Removed` is no
///     longer sticky.
///   - Otherwise take the incoming kind.
fn merge_kind(existing: Option<ChangeKind>, incoming: ChangeKind) -> ChangeKind {
    match existing {
        Some(ChangeKind::Created) if incoming == ChangeKind::Modified => ChangeKind::Created,
        _ => incoming,
    }
}

/// Resolve the kind to actually emit for a path at flush time, reconciling
/// the coalesced kind against the path's actual on-disk state.
///
/// On-disk existence is authoritative for the **Removed boundary** (it never
/// touches the Created vs Modified distinction — that is `merge_kind`'s job,
/// where the #660 discovery-hook fix lives):
///
/// - Pending `Removed` but the path is present → the file was restored, not
///   deleted: emit `Modified`. Covers platforms (e.g. macOS FSEvents under
///   load) that deliver a bare `Remove` for a git restore with no paired
///   `Create`, so the coalescer never got a Create/Modify to override it
///   (issue #823).
/// - Pending `Created`/`Modified` but the path is absent → it really is gone:
///   emit `Removed`. A backend can deliver `Remove` then a trailing
///   `Modify`-like event (name/metadata flags) for an already-deleted path,
///   which `merge_kind` coalesces to `Modified`; without this branch the
///   deletion would be lost and `tick_with_kinds` would skip its prune path.
/// - Otherwise pass the kind through unchanged.
///
/// The existence probe is authoritative only for a **definitive** answer.
/// A transient `Err` from `try_exists()` — e.g. `EIO`/`ENFILE` while an
/// arm64 macOS host is under heavy IO load (issue #1058) — proves nothing
/// about the file's state, so it must not be allowed to rewrite a write
/// event into a deletion. The reconciliation is split into the pure
/// [`reconcile_emit_kind`] so that transient-error branch is unit-testable
/// without provoking real filesystem IO errors.
fn resolve_emit_kind(path: &Path, kind: ChangeKind) -> ChangeKind {
    reconcile_emit_kind(kind, path.try_exists())
}

/// Pure existence-reconciliation step (see [`resolve_emit_kind`]). `exists`
/// is the raw `try_exists()` outcome: `Ok(true)` present, `Ok(false)`
/// genuinely absent, `Err` an IO error that tells us nothing.
///
/// - Incoming `Removed`: keep biasing to `Removed` on `Err` — we can least
///   afford to *drop* a delete, so an unknown state still surfaces as a
///   deletion (unchanged from the original behaviour). A definitive
///   `Ok(true)` means the file was restored → upgrade to `Modified` (#823).
/// - Incoming `Created`/`Modified`: a definitive `Ok(false)` still emits
///   `Removed` (a backend can deliver a trailing `Modify` for an
///   already-deleted path; without this the prune path is skipped). But on
///   a transient `Err`, PASS THE KIND THROUGH rather than downgrading to
///   `Removed` (issue #1058): the event source already told us the file was
///   written, and a phantom deletion would route a live content edit to the
///   prune regime and skip its eager re-render.
fn reconcile_emit_kind(kind: ChangeKind, exists: std::io::Result<bool>) -> ChangeKind {
    match (kind, exists) {
        // Removed boundary — a definitive on-disk answer is authoritative.
        // Accepted trade-off: a bare-Remove from a git-restore of a
        // brand-new route upgrades to Modified (never Created), so the
        // orchestrator's watch-ADD discovery hook does not fire for that
        // restored route on this tick.
        (ChangeKind::Removed, Ok(true)) => ChangeKind::Modified,
        (ChangeKind::Removed, Ok(false)) => ChangeKind::Removed,
        (ChangeKind::Removed, Err(_)) => ChangeKind::Removed,
        // Non-removed (Created/Modified): definitive "absent" → the file
        // really is gone, emit Removed so the prune path runs.
        (other, Ok(true)) => other,
        (_, Ok(false)) => ChangeKind::Removed,
        // Transient stat miss on a write/create event → do NOT downgrade.
        (other, Err(_)) => other,
    }
}

/// Force a flush once `pending` reaches this many distinct paths, even if
/// the `tick` arm has not had a chance to run. Under a sustained high-rate
/// event stream (e.g. `git checkout` of a huge tree, or a build tool
/// rewriting files in a loop) the `biased` `select!` keeps servicing the
/// `recv` arm and STARVES the `tick` arm, so `pending` would otherwise grow
/// without bound and never drain until the burst stops. The outbound
/// channel is bounded at 256; a threshold an order of magnitude below that
/// keeps memory bounded while still coalescing normal editor-save bursts
/// (which are a handful of paths) untouched.
const MAX_PENDING_BEFORE_FORCED_FLUSH: usize = 1024;

/// The debouncer loop. Runs on a tokio task.
///
/// Strategy: bridge the sync `notify` channel onto a tokio channel via
/// `spawn_blocking`, then loop with a small "wake every debounce/2"
/// timer that flushes the pending set once every path has been quiet for
/// the debounce window. This avoids per-path timer tasks and makes an
/// ordinary finite burst one global trailing-edge batch.
///
/// Starvation / livelock guard: the `select!` is `biased`, so under a
/// continuous high-rate event stream the `recv` arm fires forever and the
/// `tick` arm never runs — `pending` grows unbounded and a continuously
/// touched "hot" file (whose `last_seen` is bumped on every event) never
/// satisfies the quiet-window drain condition (livelock). To bound both,
/// the `recv` arm forces an inline flush whenever `pending` exceeds
/// [`MAX_PENDING_BEFORE_FORCED_FLUSH`] OR the wall-time since the last
/// drain exceeds the debounce window. Neither check depends on the `tick`
/// arm getting scheduled, so a sustained burst always makes progress.
async fn debouncer_task(
    raw_rx: std_mpsc::Receiver<notify::Result<Event>>,
    out_tx: mpsc::Sender<Change>,
    debounce: Duration,
    mut shutdown: oneshot::Receiver<()>,
    known_files: Arc<Mutex<HashMap<PathBuf, DirIdentity>>>,
) {
    // Bridge sync→async. A small bounded buffer is fine: notify will
    // back up briefly under bursts but we drain quickly.
    let (bridge_tx, mut bridge_rx) = mpsc::channel::<notify::Result<Event>>(1024);
    let bridge = tokio::task::spawn_blocking(move || {
        while let Ok(msg) = raw_rx.recv() {
            // blocking_send is fine: we're on a blocking thread.
            if bridge_tx.blocking_send(msg).is_err() {
                break;
            }
        }
    });

    let mut pending: HashMap<PathBuf, Pending> = HashMap::new();
    // Wall-clock of the last real drain (via the `tick` arm or recv-arm
    // forced flush). The first classified event after an empty interval
    // re-anchors it to the new burst start so idle time cannot trigger an
    // immediate flush. Empty timer polls never advance it; the recv arm can
    // therefore still force progress during a moderately hot stream.
    let mut last_drain = Instant::now();
    // Wake at half the debounce window so worst-case extra latency is
    // ~debounce + debounce/2. With the default 50ms that's ~75ms.
    let mut tick = tokio::time::interval(debounce / 2);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            biased;

            // Shutdown signal from Drop (or the async shutdown() method):
            // flush whatever we have and exit. Drop only signals — it no
            // longer aborts the task — so this is the graceful-exit path.
            _ = &mut shutdown => {
                // Shutdown observed while idle: best-effort, NON-blocking
                // flush. A saturated outbound channel must never park this
                // path or `Watcher::shutdown()` would hang (issue #1757); see
                // `drain_all_dropping` for the drop policy.
                drain_all_dropping(&mut pending, &out_tx, &known_files);
                // Do NOT fall through to `let _ = bridge.await;` below: the
                // bridge thread is parked in the synchronous `raw_rx.recv()`,
                // which closes only after `_notify` drops — and `_notify`
                // drops only when `Watcher::shutdown` RETURNS. Awaiting the
                // bridge here is a circular wait (issue #708). abort() cannot
                // cancel the parked thread, but it makes the JoinHandle return
                // immediately; the detached thread then exits once `_notify`
                // drops at the end of `shutdown()` and closes `raw_tx`.
                bridge.abort();
                return;
            }

            maybe_evt = bridge_rx.recv() => {
                let Some(res) = maybe_evt else {
                    // Bridge closed (notify watcher dropped). Flush anything
                    // still pending, then exit. The drain still races the
                    // shutdown signal, so a saturated channel cannot park it.
                    let _ = drain_all(&mut pending, &out_tx, &mut shutdown, &known_files).await;
                    break;
                };
                match res {
                    Ok(evt) => {
                        let Some(kind) = classify(&evt.kind) else {
                            // Pure-read access event (e.g. IN_OPEN, IN_CLOSE_NOWRITE on
                            // Linux inotify): drop silently to avoid the churn loop.
                            continue;
                        };
                        let now = Instant::now();
                        record_pending_event(
                            &mut pending,
                            evt.paths,
                            kind,
                            now,
                            &mut last_drain,
                        );
                        // Starvation / livelock guard (see fn docs). The `biased`
                        // `select!` lets this arm fire forever under a continuous
                        // stream, so we cannot rely on the `tick` arm to drain. Force
                        // a flush of ALL pending entries — not just the quiet ones —
                        // when either the map has grown too large OR a full debounce
                        // window has elapsed since the last drain. Draining all (not
                        // just `now - last_seen >= debounce`) is what breaks the
                        // hot-file livelock: a continuously touched path is never
                        // "quiet", so a quiet-only filter would never release it.
                        if pending.len() >= MAX_PENDING_BEFORE_FORCED_FLUSH
                            || now.duration_since(last_drain) >= debounce
                        {
                            last_drain = now;
                            match drain_all(&mut pending, &out_tx, &mut shutdown, &known_files).await {
                                DrainOutcome::Drained => {}
                                // Receiver dropped or shutdown fired mid-drain;
                                // bail out of the loop either way.
                                DrainOutcome::ReceiverGone
                                | DrainOutcome::ShutdownRequested => {
                                    bridge.abort();
                                    return;
                                }
                            }
                        }
                    }
                    Err(e) => {
                        warn!(error = %e, "notify watcher error");
                    }
                }
            }

            _ = tick.tick() => {
                let now = Instant::now();
                let ready = drain_if_globally_quiet(
                    &mut pending,
                    now,
                    debounce,
                    &mut last_drain,
                );
                match emit_ready_racing_shutdown(ready, &out_tx, &mut shutdown, &known_files).await {
                    DrainOutcome::Drained => {}
                    // Receiver dropped or shutdown fired mid-drain; bail either way.
                    DrainOutcome::ReceiverGone | DrainOutcome::ShutdownRequested => {
                        bridge.abort();
                        return;
                    }
                }
            }
        }
    }

    // bridge task exits naturally when raw_rx closes.
    let _ = bridge.await;
}

/// Coalesce one classified raw event into the pending burst and anchor a new
/// burst's elapsed-time forced boundary at its first real path. A classified
/// pathless event must not consume that anchor: the next event carrying a path
/// is still the burst start.
fn record_pending_event(
    pending: &mut HashMap<PathBuf, Pending>,
    paths: impl IntoIterator<Item = PathBuf>,
    kind: ChangeKind,
    now: Instant,
    last_drain: &mut Instant,
) {
    let pending_was_empty = pending.is_empty();
    for path in paths {
        // Coalesce the incoming kind with any already-pending kind for this
        // path across the burst window. See `merge_kind` for the full truth
        // table and rationale.
        let merged_kind = merge_kind(pending.get(&path).map(|entry| entry.kind), kind);
        pending.insert(
            path,
            Pending {
                kind: merged_kind,
                last_seen: now,
            },
        );
    }
    if pending_was_empty && !pending.is_empty() {
        *last_drain = now;
    }
}

/// Drain the whole pending burst only after its newest classified event has
/// been quiet for `debounce`. Forced drains, bridge close, and shutdown bypass
/// this ordinary trailing-edge decision at their explicit batch boundaries.
fn drain_if_globally_quiet(
    pending: &mut HashMap<PathBuf, Pending>,
    now: Instant,
    debounce: Duration,
    last_drain: &mut Instant,
) -> Vec<(PathBuf, ChangeKind)> {
    if pending
        .values()
        .any(|entry| now.duration_since(entry.last_seen) < debounce)
    {
        return Vec::new();
    }

    let ready: Vec<_> = pending
        .drain()
        .map(|(path, entry)| (path, entry.kind))
        .collect();
    if !ready.is_empty() {
        *last_drain = now;
    }
    ready
}

/// Outcome of an outbound-drain attempt that races the shutdown signal.
enum DrainOutcome {
    /// Every pending change was delivered with normal backpressured semantics.
    Drained,
    /// The outbound receiver was dropped mid-drain; the caller should bail.
    ReceiverGone,
    /// The shutdown signal fired while a send was blocked on a saturated
    /// outbound channel. The remaining changes were handled per the
    /// post-shutdown drop policy (see [`emit_ready_racing_shutdown`]); the
    /// caller must exit the loop.
    ShutdownRequested,
}

/// Drain and emit **every** pending entry, regardless of how recently it was
/// last seen. Used by the recv-arm starvation/livelock guard and the
/// bridge-closed exit path. Each blocking send races the shutdown signal — see
/// [`emit_ready_racing_shutdown`] for the semantics and drop policy.
async fn drain_all(
    pending: &mut HashMap<PathBuf, Pending>,
    out_tx: &mpsc::Sender<Change>,
    shutdown: &mut oneshot::Receiver<()>,
    known_files: &Mutex<HashMap<PathBuf, DirIdentity>>,
) -> DrainOutcome {
    let ready: Vec<(PathBuf, ChangeKind)> =
        pending.drain().map(|(path, p)| (path, p.kind)).collect();
    emit_ready_racing_shutdown(ready, out_tx, shutdown, known_files).await
}

/// Emit each `(path, kind)` — reconciling the on-disk kind via
/// [`resolve_flush_kind`] — while racing every blocking send against `shutdown`.
///
/// Normal (pre-shutdown) delivery keeps today's ordered, backpressured
/// `send().await` semantics: `shutdown` stays pending, so each send proceeds.
///
/// # Post-shutdown drop policy
///
/// A receiver that has stopped draining a full outbound channel would park a
/// `send().await` forever, and because the debouncer's `select!` has already
/// committed to the sending branch the shutdown arm can never preempt it — so
/// `Watcher::shutdown()`, which awaits the debouncer task, would hang (issue
/// #1757). To bound shutdown, every send is `select!`ed against `shutdown`.
/// Once shutdown wins a blocked send, the change in flight is dropped and every
/// remaining change is delivered best-effort with a non-blocking `try_send`
/// (silently dropped if the channel is full or closed). This trades at most a
/// tail of change notifications — the process is exiting anyway — for a
/// shutdown that always completes.
async fn emit_ready_racing_shutdown(
    ready: Vec<(PathBuf, ChangeKind)>,
    out_tx: &mpsc::Sender<Change>,
    shutdown: &mut oneshot::Receiver<()>,
    known_files: &Mutex<HashMap<PathBuf, DirIdentity>>,
) -> DrainOutcome {
    let (handoff_batch_id, handoff_batch_size) = next_handoff_batch(ready.len());
    // The process-test bundle barrier needs proof of actual delivery rather
    // than the normal handoff marker (which precedes potentially blocked sends).
    let test_delivery_paths = (handoff_batch_id != 0
        && (std::env::var_os("ZFB_DEV_TEST_NATIVE_BUNDLE_GATE").is_some()
            || std::env::var_os("ZFB_DEV_TEST_FIRST_DRAIN_GATE").is_some()))
    .then(|| {
        ready
            .iter()
            .map(|(path, _)| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    });
    let mut ready = std::collections::VecDeque::from(ready);
    while let Some((path, kind)) = ready.pop_front() {
        let kind = resolve_flush_kind(&path, kind, known_files);
        let change = Change::with_handoff_batch(path, kind, handoff_batch_id, handoff_batch_size);
        tokio::select! {
            biased;

            // Shutdown fired while this send is (or would be) blocked on a
            // saturated channel: drop the remaining tail per the policy above
            // and report that shutdown won. The change moved into the cancelled
            // `send` future below is dropped with it.
            _ = &mut *shutdown => {
                for (path, kind) in ready.drain(..) {
                    let kind = resolve_flush_kind(&path, kind, known_files);
                    let _ = out_tx.try_send(Change::with_handoff_batch(
                        path,
                        kind,
                        handoff_batch_id,
                        handoff_batch_size,
                    ));
                }
                return DrainOutcome::ShutdownRequested;
            }

            res = out_tx.send(change) => {
                if res.is_err() {
                    return DrainOutcome::ReceiverGone;
                }
            }
        }
    }
    if let Some(paths) = test_delivery_paths {
        eprintln!("[zfb-timing] watcher test delivery: {paths}");
    }
    DrainOutcome::Drained
}

/// Best-effort, NON-blocking flush of every pending entry, used by the idle
/// shutdown arm where the shutdown signal has already been observed. Follows
/// the same post-shutdown drop policy as [`emit_ready_racing_shutdown`]: a
/// change the saturated (or closed) channel cannot accept immediately is
/// dropped rather than awaited, so this can never park `Watcher::shutdown()`.
fn drain_all_dropping(
    pending: &mut HashMap<PathBuf, Pending>,
    out_tx: &mpsc::Sender<Change>,
    known_files: &Mutex<HashMap<PathBuf, DirIdentity>>,
) {
    let (handoff_batch_id, handoff_batch_size) = next_handoff_batch(pending.len());
    for (path, p) in pending.drain() {
        let kind = resolve_flush_kind(&path, p.kind, known_files);
        let _ = out_tx.try_send(Change::with_handoff_batch(
            path,
            kind,
            handoff_batch_id,
            handoff_batch_size,
        ));
    }
}

#[cfg(test)]
mod tests {
    /// #5299: Windows reports `pages\posts` as `Modify(Any)` when a file in
    /// it is written; that shape and the poll backend's mtime change are
    /// folder-content changes, a rename and a create are not.
    #[test]
    fn folder_content_changes_are_the_non_rename_modifies() {
        use notify::event::{CreateKind, DataChange, MetadataKind, ModifyKind, RenameMode};
        for kind in [
            EventKind::Modify(ModifyKind::Any),
            EventKind::Modify(ModifyKind::Data(DataChange::Any)),
            EventKind::Modify(ModifyKind::Metadata(MetadataKind::WriteTime)),
            EventKind::Modify(ModifyKind::Other),
        ] {
            assert!(is_folder_content_change(&kind), "{kind:?}");
        }
        for kind in [
            EventKind::Modify(ModifyKind::Name(RenameMode::To)),
            EventKind::Modify(ModifyKind::Name(RenameMode::Any)),
            EventKind::Create(CreateKind::Folder),
            EventKind::Remove(notify::event::RemoveKind::Folder),
            EventKind::Any,
        ] {
            assert!(!is_folder_content_change(&kind), "{kind:?}");
        }
    }

    /// #5383: FSEvents reports `Create(Folder)` for a directory that
    /// already existed, both as a replay of the pre-watch tree and as a
    /// listing change. The same identity is dropped; a new directory, a
    /// replaced directory, and a path that is no longer a directory pass.
    #[test]
    fn fsevents_create_of_a_known_folder_is_dropped() {
        use super::*;
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().canonicalize().expect("canonicalize");
        let posts = root.join("pages/posts");
        std::fs::create_dir_all(&posts).expect("pages/posts");
        let known = Mutex::new(HashMap::new());
        remember_existing_dirs(&root, &known);

        assert!(
            drop_known_folder_create(&posts, &known),
            "a Create for a folder that already existed is the FSEvents listing/replay shape"
        );
        assert!(
            drop_known_folder_create(&root, &known),
            "the watch root itself is a known folder"
        );

        let created = root.join("pages/new");
        std::fs::create_dir(&created).expect("pages/new");
        assert!(
            !drop_known_folder_create(&created, &known),
            "a folder created after the watch was armed must still be delivered"
        );
        assert!(
            drop_known_folder_create(&created, &known),
            "a later Create for that same new folder is a listing change"
        );

        std::fs::rename(&posts, root.join("pages/moved")).expect("rename posts");
        assert!(
            !drop_known_folder_create(&posts, &known),
            "a Create whose path is no longer a directory must pass"
        );

        std::fs::create_dir(&posts).expect("recreate posts");
        assert!(
            !drop_known_folder_create(&posts, &known),
            "a folder replaced at its path has a new identity and must pass"
        );

        let file = root.join("pages/new/a.md");
        std::fs::write(&file, b"# a\n").expect("file");
        assert!(
            !drop_known_folder_create(&file, &known),
            "a file Create is never a folder Create"
        );
    }

    /// #5410: FSEvents reports an in-place overwrite of an existing file as
    /// `Create(File)`. The same identity is rewritten to `Modified`; a new
    /// file, a replaced file, and a directory Create stay as they are.
    #[test]
    fn known_file_created_is_rewritten_to_modified() {
        use super::*;
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().canonicalize().expect("canonicalize");
        let existing = root.join("styles/global.css");
        std::fs::create_dir_all(existing.parent().unwrap()).expect("styles");
        std::fs::write(&existing, b".v1 {}\n").expect("global.css");
        let known = Mutex::new(HashMap::new());
        remember_existing_files(&root, &known, &boot_known_file_walk_skips());

        assert_eq!(
            rewrite_known_file_created(&existing, ChangeKind::Created, &known),
            ChangeKind::Modified,
            "an overwrite of a file that already existed is an edit"
        );
        assert_eq!(
            rewrite_known_file_created(&existing, ChangeKind::Modified, &known),
            ChangeKind::Modified
        );

        let created = root.join("styles/new.css");
        std::fs::write(&created, b".new {}\n").expect("new.css");
        assert_eq!(
            rewrite_known_file_created(&created, ChangeKind::Created, &known),
            ChangeKind::Created,
            "a file created after the watch was armed stays Created"
        );
        assert_eq!(
            rewrite_known_file_created(&created, ChangeKind::Created, &known),
            ChangeKind::Modified,
            "a later Created for that same new file is an edit"
        );

        rewrite_known_file_created(&existing, ChangeKind::Removed, &known);
        std::fs::remove_file(&existing).expect("remove global.css");
        std::fs::write(&existing, b".v2 {}\n").expect("recreate global.css");
        assert_eq!(
            rewrite_known_file_created(&existing, ChangeKind::Created, &known),
            ChangeKind::Created,
            "a file replaced at its path has a new identity and stays Created"
        );

        let folder = root.join("styles");
        assert_eq!(
            rewrite_known_file_created(&folder, ChangeKind::Created, &known),
            ChangeKind::Created,
            "a directory Create is not rewritten"
        );
    }

    /// Identity recording for a recursive root must not walk `node_modules`
    /// or `.git`, and must not follow a directory symlink (including a
    /// cycle back to the root).
    #[test]
    fn known_file_walk_skips_ignored_dirs_and_directory_symlinks() {
        use super::*;
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().canonicalize().expect("canonicalize");
        let source = root.join("styles/global.css");
        std::fs::create_dir_all(source.parent().unwrap()).expect("styles");
        std::fs::write(&source, b".v1 {}\n").expect("global.css");
        let skipped = root.join("node_modules/pkg/index.js");
        std::fs::create_dir_all(skipped.parent().unwrap()).expect("node_modules");
        std::fs::write(&skipped, b"export {}\n").expect("package file");
        let git_file = root.join(".git/HEAD");
        std::fs::create_dir_all(git_file.parent().unwrap()).expect(".git");
        std::fs::write(&git_file, b"ref: refs/heads/main\n").expect("HEAD");
        #[cfg(unix)]
        let outside_dir = tempfile::tempdir().expect("outside tempdir");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&root, root.join("styles/cycle")).expect("cycle symlink");
            let outside = outside_dir.path().canonicalize().expect("outside");
            std::fs::write(outside.join("secret.css"), b".secret {}\n").expect("secret");
            std::os::unix::fs::symlink(&outside, root.join("styles/outside"))
                .expect("outside symlink");
        }

        let known = Mutex::new(HashMap::new());
        remember_existing_files(&root, &known, &boot_known_file_walk_skips());
        let known = lock_ignoring_poison(&known);
        assert!(
            known.contains_key(&canonical_identity(&source)),
            "a source file under the recursive root is recorded"
        );
        assert!(
            !known.contains_key(&canonical_identity(&skipped)),
            "node_modules is not walked for file identities"
        );
        assert!(
            !known.contains_key(&canonical_identity(&git_file)),
            ".git is not walked for file identities"
        );
        #[cfg(unix)]
        {
            let secret = outside_dir.path().join("secret.css");
            assert!(
                !known.contains_key(&canonical_identity(&secret)),
                "a directory symlink is not followed"
            );
        }
    }

    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    #[test]
    fn global_quiet_waits_for_newest_pending_path() {
        let debounce = Duration::from_millis(50);
        let now = Instant::now();
        let initial_last_drain = now - debounce;
        let mut last_drain = initial_last_drain;
        let older = PathBuf::from("older.txt");
        let newer = PathBuf::from("newer.txt");
        let mut pending = HashMap::from([
            (
                older.clone(),
                Pending {
                    kind: ChangeKind::Modified,
                    last_seen: now - debounce - debounce,
                },
            ),
            (
                newer.clone(),
                Pending {
                    kind: ChangeKind::Created,
                    last_seen: now - debounce / 2,
                },
            ),
        ]);

        let before_global_quiet =
            drain_if_globally_quiet(&mut pending, now, debounce, &mut last_drain);
        assert!(
            before_global_quiet.is_empty(),
            "an individually quiet path must wait for the newest path in the batch",
        );
        assert_eq!(pending.len(), 2, "the pending burst must remain intact");
        assert_eq!(
            last_drain, initial_last_drain,
            "an empty timer poll must not postpone the elapsed forced-drain boundary",
        );

        let quiet_at = now + debounce;
        let mut after_global_quiet =
            drain_if_globally_quiet(&mut pending, quiet_at, debounce, &mut last_drain);
        after_global_quiet.sort_by(|(left, _), (right, _)| left.cmp(right));
        assert_eq!(
            after_global_quiet,
            vec![(newer, ChangeKind::Created), (older, ChangeKind::Modified),],
            "the entire burst must drain together after its newest path is quiet",
        );
        assert!(pending.is_empty());
        assert_eq!(last_drain, quiet_at, "a real drain advances the boundary");
    }

    #[test]
    fn empty_global_quiet_poll_does_not_livelock_a_moderately_hot_burst() {
        let debounce = Duration::from_millis(50);
        let burst_started = Instant::now();
        let timer_poll = burst_started + Duration::from_millis(25);
        let mut last_drain = burst_started;
        let mut pending = HashMap::from([(
            PathBuf::from("hot.txt"),
            Pending {
                kind: ChangeKind::Modified,
                last_seen: timer_poll,
            },
        )]);

        let ready = drain_if_globally_quiet(&mut pending, timer_poll, debounce, &mut last_drain);

        assert!(ready.is_empty(), "the hot path is not globally quiet yet");
        assert_eq!(
            last_drain, burst_started,
            "an empty poll must preserve the real burst/drain boundary",
        );
        let next_hot_event = burst_started + debounce;
        assert!(
            next_hot_event.duration_since(last_drain) >= debounce,
            "the existing elapsed-time guard must be able to force a mid-stream drain",
        );
    }

    #[test]
    fn first_real_path_anchors_elapsed_force_boundary_after_idle() {
        let debounce = Duration::from_millis(50);
        let now = Instant::now();
        let old_drain = now - debounce - debounce;
        let mut last_drain = old_drain;
        let mut pending = HashMap::new();

        record_pending_event(
            &mut pending,
            std::iter::empty(),
            ChangeKind::Modified,
            now,
            &mut last_drain,
        );
        assert!(pending.is_empty());
        assert_eq!(
            last_drain, old_drain,
            "a pathless event must not consume the next burst's anchor",
        );

        record_pending_event(
            &mut pending,
            [PathBuf::from("first.txt")],
            ChangeKind::Modified,
            now,
            &mut last_drain,
        );
        assert_eq!(last_drain, now, "the first real path starts the burst");
        assert!(
            now.duration_since(last_drain) < debounce,
            "the first event after a long idle must not force an immediate drain",
        );

        let second_at = now + Duration::from_millis(10);
        record_pending_event(
            &mut pending,
            [PathBuf::from("second.txt")],
            ChangeKind::Created,
            second_at,
            &mut last_drain,
        );
        assert_eq!(
            last_drain, now,
            "later paths in the same pending burst must not move the forced boundary",
        );
    }

    #[test]
    fn classify_create_is_created() {
        use notify::event::{CreateKind, EventKind};
        assert_eq!(
            classify(&EventKind::Create(CreateKind::File)),
            Some(ChangeKind::Created)
        );
    }

    #[test]
    fn classify_remove_is_removed() {
        use notify::event::{EventKind, RemoveKind};
        assert_eq!(
            classify(&EventKind::Remove(RemoveKind::File)),
            Some(ChangeKind::Removed)
        );
    }

    #[test]
    fn classify_unknown_is_modified() {
        use notify::event::EventKind;
        assert_eq!(classify(&EventKind::Any), Some(ChangeKind::Modified));
        assert_eq!(classify(&EventKind::Other), Some(ChangeKind::Modified));
    }

    #[test]
    fn classify_access_close_write_is_modified() {
        use notify::event::{AccessKind, AccessMode, EventKind};
        // IN_CLOSE_WRITE: a file was written and closed — treat as Modified.
        assert_eq!(
            classify(&EventKind::Access(AccessKind::Close(AccessMode::Write))),
            Some(ChangeKind::Modified),
            "IN_CLOSE_WRITE must surface as Modified",
        );
    }

    #[test]
    fn classify_pure_read_access_is_none() {
        use notify::event::{AccessKind, AccessMode, EventKind};
        // IN_OPEN: file opened for reading — must be dropped to prevent churn loop.
        assert_eq!(
            classify(&EventKind::Access(AccessKind::Open(AccessMode::Any))),
            None,
            "IN_OPEN must be dropped (pure read)",
        );
        // IN_CLOSE_NOWRITE: file closed after read-only access — must be dropped.
        assert_eq!(
            classify(&EventKind::Access(AccessKind::Close(AccessMode::Read))),
            None,
            "IN_CLOSE_NOWRITE must be dropped (pure read)",
        );
        // AccessKind::Read, Any, Other — pure read variants; also dropped.
        assert_eq!(classify(&EventKind::Access(AccessKind::Any)), None);
        assert_eq!(classify(&EventKind::Access(AccessKind::Other)), None);
    }

    // ---------------------------------------------------------------------------
    // Burst-coalescing merge tests for `merge_kind` (the production helper).
    //
    // Two coalescing rules are exercised here:
    //   - The "sticky Created" fix (issue #660): `fs::write` to a brand-new
    //     path fires Create then one or more Modify events within the debounce
    //     window. Collapsing the burst to `Modified` would drop the `Created`
    //     signal the watch-ADD discovery hook relies on, so `(Created,
    //     Modified) → Created`.
    //   - The git-restore fix (issue #823): git's restore path unlinks then
    //     recreates a tracked file. A pending `Removed` must NOT be sticky —
    //     a subsequent Create/Modify on the same path overrides it, so the
    //     restored file surfaces as a real change rather than a stale deletion.
    // ---------------------------------------------------------------------------

    #[test]
    fn created_then_modified_stays_created() {
        // A new file write on macOS fires Create→Modify; the downstream
        // discovery hook requires Created.
        assert_eq!(
            merge_kind(Some(ChangeKind::Created), ChangeKind::Modified),
            ChangeKind::Created,
            "Created must survive a subsequent Modified in the same burst",
        );
    }

    #[test]
    fn created_then_removed_becomes_removed() {
        // Created then immediately Removed: file is gone; Removed wins.
        assert_eq!(
            merge_kind(Some(ChangeKind::Created), ChangeKind::Removed),
            ChangeKind::Removed,
        );
    }

    #[test]
    fn modified_then_removed_becomes_removed() {
        assert_eq!(
            merge_kind(Some(ChangeKind::Modified), ChangeKind::Removed),
            ChangeKind::Removed,
        );
    }

    #[test]
    fn removed_then_recreate_overrides() {
        // Issue #823: a git restore (unlink + recreate) lands as Remove→Create
        // (or Remove→Modify) on the same path within the debounce window. The
        // recreate MUST override the pending Removed so the page rebuilds
        // instead of being treated as a deletion. A repeated Removed stays
        // Removed (a genuine delete).
        assert_eq!(
            merge_kind(Some(ChangeKind::Removed), ChangeKind::Created),
            ChangeKind::Created,
            "a Create after a pending Removed must override it (git restore)",
        );
        assert_eq!(
            merge_kind(Some(ChangeKind::Removed), ChangeKind::Modified),
            ChangeKind::Modified,
            "a Modify after a pending Removed must override it (git restore)",
        );
        assert_eq!(
            merge_kind(Some(ChangeKind::Removed), ChangeKind::Removed),
            ChangeKind::Removed,
        );
    }

    #[test]
    fn no_prior_takes_incoming_kind() {
        assert_eq!(merge_kind(None, ChangeKind::Created), ChangeKind::Created);
        assert_eq!(merge_kind(None, ChangeKind::Modified), ChangeKind::Modified);
        assert_eq!(merge_kind(None, ChangeKind::Removed), ChangeKind::Removed);
    }

    #[test]
    fn modified_then_created_upgrades_to_created() {
        // Unusual but possible: Modify event arrives before Create (OS ordering).
        // The incoming Created must win over the prior Modified.
        assert_eq!(
            merge_kind(Some(ChangeKind::Modified), ChangeKind::Created),
            ChangeKind::Created,
        );
    }

    // ---------------------------------------------------------------------------
    // Flush-time existence reconciliation (`resolve_emit_kind`) — issue #823
    // defense-in-depth. If a path's pending kind is Removed but the file is
    // present on disk at flush time, it was restored (e.g. git checkout that
    // emitted only a bare Remove on this platform): emit Modified, not Removed.
    // ---------------------------------------------------------------------------

    #[test]
    fn resolve_emit_kind_removed_but_present_becomes_modified() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let file = tmp.path().join("restored.txt");
        std::fs::write(&file, b"hello").expect("write");
        assert_eq!(
            resolve_emit_kind(&file, ChangeKind::Removed),
            ChangeKind::Modified,
            "Removed for an existing path means it was restored",
        );
    }

    #[test]
    fn resolve_emit_kind_removed_and_absent_stays_removed() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let file = tmp.path().join("gone.txt");
        assert_eq!(
            resolve_emit_kind(&file, ChangeKind::Removed),
            ChangeKind::Removed,
            "Removed for a missing path is a genuine deletion",
        );
    }

    #[test]
    fn resolve_emit_kind_present_non_removed_is_passthrough() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let file = tmp.path().join("any.txt");
        std::fs::write(&file, b"x").expect("write");
        assert_eq!(
            resolve_emit_kind(&file, ChangeKind::Created),
            ChangeKind::Created
        );
        assert_eq!(
            resolve_emit_kind(&file, ChangeKind::Modified),
            ChangeKind::Modified
        );
    }

    #[test]
    fn resolve_emit_kind_absent_non_removed_becomes_removed() {
        // A real deletion can land as Remove→Modify (trailing name/metadata
        // event) for an already-gone path; merge_kind coalesces that to
        // Modified, so flush-time existence must downgrade it back to Removed
        // or the orchestrator skips its prune path.
        let tmp = tempfile::tempdir().expect("tempdir");
        let file = tmp.path().join("gone.txt");
        assert_eq!(
            resolve_emit_kind(&file, ChangeKind::Modified),
            ChangeKind::Removed,
            "Modified for a missing path is a genuine deletion",
        );
        assert_eq!(
            resolve_emit_kind(&file, ChangeKind::Created),
            ChangeKind::Removed,
            "Created for a missing path is a genuine deletion",
        );
    }

    // ---------------------------------------------------------------------------
    // Transient stat-miss reconciliation (`reconcile_emit_kind`) — issue #1058.
    // Under heavy IO load on arm64 macOS, `try_exists()` can return an `Err`
    // (transient EIO/ENFILE) for a file that was just written. That unknown
    // state must NOT downgrade a live write event to a phantom deletion, or the
    // edit is routed to the prune regime and never eagerly re-rendered.
    // ---------------------------------------------------------------------------

    fn transient_err() -> std::io::Result<bool> {
        Err(std::io::Error::other("transient stat miss"))
    }

    #[test]
    fn reconcile_emit_kind_write_event_with_io_error_passes_through() {
        assert_eq!(
            reconcile_emit_kind(ChangeKind::Modified, transient_err()),
            ChangeKind::Modified,
            "a transient stat miss must not turn a Modified into a deletion (#1058)",
        );
        assert_eq!(
            reconcile_emit_kind(ChangeKind::Created, transient_err()),
            ChangeKind::Created,
            "a transient stat miss must not turn a Created into a deletion (#1058)",
        );
    }

    #[test]
    fn reconcile_emit_kind_removed_with_io_error_stays_removed() {
        // A delete is the change we can least afford to drop, so an unknown
        // state for an incoming Removed still surfaces as Removed.
        assert_eq!(
            reconcile_emit_kind(ChangeKind::Removed, transient_err()),
            ChangeKind::Removed,
        );
    }

    #[test]
    fn reconcile_emit_kind_definitive_answers_match_legacy_matrix() {
        // Every definitive (Ok) answer preserves the pre-#1058 behaviour.
        assert_eq!(
            reconcile_emit_kind(ChangeKind::Removed, Ok(true)),
            ChangeKind::Modified,
        );
        assert_eq!(
            reconcile_emit_kind(ChangeKind::Removed, Ok(false)),
            ChangeKind::Removed,
        );
        assert_eq!(
            reconcile_emit_kind(ChangeKind::Modified, Ok(true)),
            ChangeKind::Modified
        );
        assert_eq!(
            reconcile_emit_kind(ChangeKind::Created, Ok(true)),
            ChangeKind::Created
        );
        assert_eq!(
            reconcile_emit_kind(ChangeKind::Modified, Ok(false)),
            ChangeKind::Removed
        );
        assert_eq!(
            reconcile_emit_kind(ChangeKind::Created, Ok(false)),
            ChangeKind::Removed
        );
    }

    /// Regression test for the `Watcher::shutdown()` circular-wait deadlock
    /// (issue #708 / sub-issue #759). Before the fix, the shutdown-signal
    /// branch flushed then fell through to `let _ = bridge.await;`, but the
    /// bridge `spawn_blocking` task is parked in `raw_rx.recv()`, which only
    /// closes when `_notify` drops — and `_notify` drops only when `shutdown`
    /// RETURNS. So `shutdown().await` could never complete. The timeout here
    /// is the guard: it fails (rather than hangs the whole suite) if the
    /// deadlock ever returns.
    #[tokio::test]
    async fn shutdown_returns_within_timeout() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (watcher, _rx) =
            Watcher::start(tmp.path(), std::iter::once(".")).expect("watcher start");

        tokio::time::timeout(Duration::from_secs(3), watcher.shutdown())
            .await
            .expect("Watcher::shutdown() must complete (circular-wait deadlock regression)");
    }

    /// A zero poll interval must be rejected at construction (codex review
    /// of sub-issue #2173): notify accepts `Duration::ZERO` and busy-loops
    /// its poll thread, rescanning every watched tree with no pause.
    #[tokio::test]
    async fn poll_backend_zero_interval_fails_construction() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let result = Watcher::start_with_options(
            tmp.path(),
            std::iter::once("."),
            std::iter::empty::<&Path>(),
            WatchOptions::default().with_backend(WatchBackend::Poll {
                interval: Duration::ZERO,
            }),
        );
        assert!(
            result.is_err(),
            "a zero poll interval must fail construction, not busy-loop"
        );
    }

    /// Regression test for the saturated-outbound-channel shutdown hang (issue
    /// #1757). Before the fix, the debouncer's flush sites (`tick` arm, recv-arm
    /// forced flush, shutdown-arm flush) each did a bare `out_tx.send(..).await`.
    /// A receiver that has stopped draining a full channel parks that send
    /// forever, and because the `biased select!` has already committed to the
    /// sending branch the shutdown arm can never preempt it — so
    /// `Watcher::shutdown()` (which awaits the debouncer handle) hangs.
    ///
    /// This drives `debouncer_task` directly (the same synthetic-`raw_rx` seam
    /// the coalescing tests use) so the saturation is deterministic — we fill
    /// the outbound channel to its exact capacity barrier via `try_send`
    /// (never assuming ">256 events happened") and hold a live, UNDRAINED
    /// receiver throughout. Awaiting the spawned task under a 3s timeout is
    /// exactly what `Watcher::shutdown()` does internally (signal, then await
    /// the debouncer handle). The receiver is dropped only AFTER that assertion
    /// — dropping it earlier would release the parked send and let a buggy
    /// implementation pass.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_completes_when_outbound_channel_is_saturated() {
        let (out_tx, out_rx) = mpsc::channel::<Change>(256);

        // Deterministically saturate the channel via a clone the test keeps,
        // stopping the instant `try_send` reports the capacity barrier (`Full`).
        let filler = out_tx.clone();
        let mut filled = 0usize;
        loop {
            match filler.try_send(Change::new(
                PathBuf::from(format!("/synthetic/fill_{filled}.txt")),
                ChangeKind::Modified,
            )) {
                Ok(()) => filled += 1,
                Err(mpsc::error::TrySendError::Full(_)) => break,
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    unreachable!("receiver is held, channel cannot be closed")
                }
            }
        }
        assert!(
            filled > 0,
            "channel must accept changes before reporting Full"
        );

        let (raw_tx, raw_rx) = std_mpsc::channel::<notify::Result<Event>>();
        let (shutdown_tx, shutdown_rx) = oneshot::channel();

        // Short debounce so the fed event reaches a flush quickly; that flush
        // then parks on the already-full channel.
        let debounce = Duration::from_millis(20);
        let task = tokio::spawn(debouncer_task(
            raw_rx,
            out_tx,
            debounce,
            shutdown_rx,
            Arc::new(Mutex::new(HashMap::new())),
        ));

        // Feed one event. Once the debouncer flushes it, the send parks on the
        // saturated channel — the undrained receiver never releases a slot — so
        // the task is committed to the sending `select!` branch (the exact
        // pre-fix hang condition).
        raw_tx
            .send(modify_event(Path::new("/synthetic/hot.txt")))
            .expect("feed synthetic event");

        // The parked send is a stable state (a full channel with no draining
        // receiver never unblocks), so a few debounce windows deterministically
        // land the task in it before we signal.
        tokio::time::sleep(debounce * 5).await;

        // Signal shutdown. With the fix, every blocking send races this signal,
        // so shutdown preempts the parked send and the task exits. Without it
        // the send is an un-preemptible `.await` and the task hangs forever.
        let _ = shutdown_tx.send(());

        tokio::time::timeout(Duration::from_secs(3), task)
            .await
            .expect(
                "debouncer must exit after shutdown despite a saturated outbound channel (#1757)",
            )
            .expect("debouncer task must not panic");

        // Only NOW release the receiver (see the doc comment).
        drop(out_rx);
        drop(filler);
        drop(raw_tx);
    }

    // ---------------------------------------------------------------------------
    // Real-watcher integration tests for issue #823 (git-restore not picked up).
    //
    // These drive a live `notify` watcher in a tempdir and assert that a
    // git-restore-shaped mutation — `remove_file(target)` then re-creating the
    // same path — surfaces as a NON-`Removed` change. We assert "not Removed"
    // (rather than an exact kind) because FSEvents/inotify may coalesce the
    // remove+recreate into a single Create, deliver Remove→Create, or (under
    // load) emit only a bare Remove that the `resolve_emit_kind` existence
    // check then upgrades to Modified. All three paths must reach the rebuild
    // loop, so the only wrong outcome is a surviving `Removed`.
    //
    // Timing is deliberately generous (200ms debounce, multi-second drain
    // deadlines) so the tests stay reliable on a busy CI runner.
    // ---------------------------------------------------------------------------

    /// Collect changes touching `target` until `deadline`, returning the last
    /// kind seen for that path (or `None` if no event arrived in time).
    async fn last_kind_for(
        rx: &mut mpsc::Receiver<Change>,
        target: &Path,
        deadline: Duration,
    ) -> Option<ChangeKind> {
        let mut seen = None;
        let _ = tokio::time::timeout(deadline, async {
            while let Some(change) = rx.recv().await {
                if change.path == target {
                    seen = Some(change.kind);
                }
            }
        })
        .await;
        seen
    }

    async fn next_kind_for(
        rx: &mut mpsc::Receiver<Change>,
        target: &Path,
        deadline: Duration,
    ) -> Option<ChangeKind> {
        tokio::time::timeout(deadline, async {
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dynamic_dependency_parent_observes_edit_delete_and_recreate_outside_boot_roots() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().canonicalize().expect("canonicalize tempdir");
        std::fs::create_dir_all(root.join("pages")).expect("pages dir");
        std::fs::create_dir_all(root.join("lib")).expect("lib dir");
        let dependency = root.join("lib/worker-helper.ts");
        std::fs::write(&dependency, "export const marker = 'one';\n").expect("seed helper");

        // `lib/` is deliberately absent from the boot roots. The worker graph
        // is discovered during the boot islands pass and registers this file
        // dynamically by watching its parent directory.
        let (mut watcher, mut rx) = Watcher::start_with_debounce(
            &root,
            std::iter::once("pages"),
            Duration::from_millis(50),
        )
        .expect("watcher start");
        watcher.watch_additional_files([&dependency]);
        tokio::time::sleep(Duration::from_millis(100)).await;
        while rx.try_recv().is_ok() {}

        std::fs::write(&dependency, "export const marker = 'two';\n").expect("edit helper");
        assert!(
            matches!(
                next_kind_for(&mut rx, &dependency, Duration::from_secs(3)).await,
                Some(ChangeKind::Created) | Some(ChangeKind::Modified)
            ),
            "outside-root worker helper edit must reach the watcher"
        );

        std::fs::remove_file(&dependency).expect("delete helper");
        assert_eq!(
            next_kind_for(&mut rx, &dependency, Duration::from_secs(3)).await,
            Some(ChangeKind::Removed),
            "watching the parent must preserve delete visibility"
        );

        std::fs::write(&dependency, "export const marker = 'three';\n").expect("recreate helper");
        assert!(
            matches!(
                next_kind_for(&mut rx, &dependency, Duration::from_secs(3)).await,
                Some(ChangeKind::Created) | Some(ChangeKind::Modified)
            ),
            "watching the parent must preserve recreate visibility"
        );

        watcher.shutdown().await;
    }

    /// `watch_additional_files` returns exactly the parent directories NEWLY
    /// watched by the call — the observable the dev orchestrator surfaces as the
    /// #1678 `watch-extra registered:` signal. A dependency whose parent is
    /// already covered by a recursive boot root (the in-project / non-workspace
    /// case) yields NOTHING, so a project without workspace siblings registers
    /// no new directory and emits no signal (issue #1678 acceptance: non-
    /// workspace projects' watch set is unchanged).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn watch_additional_files_returns_only_newly_watched_out_of_root_parents() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().canonicalize().expect("canonicalize tempdir");
        std::fs::create_dir_all(root.join("src")).expect("src dir");
        std::fs::create_dir_all(root.join("sibling")).expect("sibling dir");
        let in_root_dep = root.join("src/in-root.ts");
        let sibling_dep = root.join("sibling/sib.frag");
        std::fs::write(&in_root_dep, "in-root\n").expect("seed in-root dep");
        std::fs::write(&sibling_dep, "sib\n").expect("seed sibling dep");

        // `src` is a recursive boot root; `sibling` is not.
        let (mut watcher, _rx) =
            Watcher::start_with_debounce(&root, std::iter::once("src"), Duration::from_millis(50))
                .expect("watcher start");

        // The in-root dependency's parent is already recursively covered, so it
        // registers nothing; only the out-of-root sibling parent is newly
        // watched and returned.
        let newly = watcher.watch_additional_files([in_root_dep.clone(), sibling_dep.clone()]);
        assert_eq!(
            newly,
            vec![root.join("sibling")],
            "only the out-of-root sibling parent is newly watched"
        );

        // Re-registering an already-watched parent is idempotent: nothing new.
        let again = watcher.watch_additional_files([sibling_dep]);
        assert!(
            again.is_empty(),
            "re-registering an already-watched sibling parent must be a no-op, got {again:?}"
        );

        watcher.shutdown().await;
    }

    /// `git checkout -- <file>` unlinks then recreates the tracked file. The
    /// watcher must report a non-`Removed` change so the dev server re-renders
    /// instead of serving the pre-restore page forever (issue #823).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn git_restore_remove_then_write_is_reported() {
        // FSEvents reports canonical paths (/var/folders → /private/...), so
        // canonicalize the root before watching to match received paths.
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().canonicalize().expect("canonicalize tempdir");
        let target = root.join("hello.txt");
        std::fs::write(&target, b"original\n").expect("seed file");

        let debounce = Duration::from_millis(200);
        let (watcher, mut rx) = Watcher::start_with_debounce(&root, std::iter::once("."), debounce)
            .expect("watcher start");

        // Let the OS watch settle and drain the seed/create noise.
        let _ = last_kind_for(&mut rx, &target, Duration::from_millis(500)).await;

        // Simulate git's write_entry: unlink, then recreate with new bytes.
        std::fs::remove_file(&target).expect("remove");
        std::fs::write(&target, b"restored\n").expect("recreate");

        let kind = last_kind_for(&mut rx, &target, Duration::from_secs(3)).await;
        assert!(
            matches!(kind, Some(ChangeKind::Created) | Some(ChangeKind::Modified)),
            "git restore (remove+write) must surface a non-Removed change, got {kind:?}",
        );

        watcher.shutdown().await;
    }

    /// The other git-restore shape: unlink the target, then rename a temp file
    /// over it (atomic replace, new inode). Must also report non-`Removed`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn git_restore_remove_then_rename_over_is_reported() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().canonicalize().expect("canonicalize tempdir");
        let target = root.join("hello.txt");
        std::fs::write(&target, b"original\n").expect("seed file");

        let debounce = Duration::from_millis(200);
        let (watcher, mut rx) = Watcher::start_with_debounce(&root, std::iter::once("."), debounce)
            .expect("watcher start");

        let _ = last_kind_for(&mut rx, &target, Duration::from_millis(500)).await;

        std::fs::remove_file(&target).expect("remove");
        let staged = root.join("hello.txt.tmp");
        std::fs::write(&staged, b"restored\n").expect("stage");
        std::fs::rename(&staged, &target).expect("rename over");

        let kind = last_kind_for(&mut rx, &target, Duration::from_secs(3)).await;
        assert!(
            matches!(kind, Some(ChangeKind::Created) | Some(ChangeKind::Modified)),
            "git restore (remove+rename-over) must surface a non-Removed change, got {kind:?}",
        );

        watcher.shutdown().await;
    }

    // ---------------------------------------------------------------------------
    // Starvation / livelock regression (sub #1138 ← source #1113).
    //
    // Under a *continuous* high-rate event stream the `biased` `select!` in
    // `debouncer_task` services the `recv` arm forever and STARVES the `tick`
    // arm, so the quiet-window drain never runs while the burst is in flight.
    // Worse, a single continuously rewritten "hot" file has its `last_seen`
    // bumped on every event, so it is never "quiet" — a quiet-only filter would
    // livelock and never release it until the stream stops.
    //
    // We drive `debouncer_task` DIRECTLY with a synthetic saturating stream
    // rather than through a live `notify` watcher: the kernel's inotify layer
    // coalesces rapid writes to one path down to a handful of events, so a
    // real-FS writer cannot reliably reproduce the saturating stream the bug
    // needs. Feeding the sync `raw_rx` channel ourselves gives a deterministic,
    // platform-independent reproduction of the exact `select!` pathology.
    //
    // Mid-burst proof, BY CONSTRUCTION (issue #1357 ← source #1355): the two
    // tests below used to prove "flushed while still streaming" with a
    // timing ratio — a fixed 2s producer vs. a 1s consumer deadline. Under
    // CPU pressure that 1s deadline is a bare-timing-wait flake (CLAUDE.md,
    // "Testing": wait on conditions, never on sleeps) even though the
    // debouncer behaved correctly. Nothing in the product contract (the
    // starvation guard at lines 507-525 above) promises a 1s max latency —
    // that number was test convenience, not spec.
    //
    // Instead, each producer streams with no sleep (load-bearing: keeping an
    // event always buffered is what makes the `biased` recv arm win every
    // `select!` and starve `tick`, per the comment above) until the CONSUMER
    // sets a shared `done` flag once it has observed its per-test condition
    // (see each test below), bounded by `PRODUCER_FAILSAFE_CAP` as a
    // give-up-only backstop. Because the producer only stops when told to
    // (or the cap is hit), any condition the consumer observes was
    // necessarily satisfied WHILE the producer was still streaming — no
    // timing ratio needed. Every remaining timeout below (the consumer's
    // `tokio::time::timeout` and the producer's cap) is a give-up failsafe
    // that bounds worst-case test runtime on a regression, never a proof
    // deadline — same framing as the `drive()` helper's 5s timeout below and
    // `zfb_test_utils::watcher_live_handshake`'s deadline
    // (crates/zfb-test-utils/src/watcher_handshake.rs:135-198).
    // ---------------------------------------------------------------------------

    /// Give-up failsafe for the consumer's `tokio::time::timeout` in the two
    /// sustained-burst tests below — bounds worst-case test runtime if a
    /// regression starves the debouncer forever. NOT a proof deadline: the
    /// mid-burst proof comes from the `done`-flag construction described
    /// above, not from this number. Kept strictly less than
    /// `PRODUCER_FAILSAFE_CAP` so a regressed debouncer times out the
    /// consumer (a clean test failure) instead of the producer thread
    /// outliving it.
    const CONSUMER_FAILSAFE: Duration = Duration::from_secs(30);

    /// Give-up cap on the producer thread's streaming loop in the two
    /// sustained-burst tests below. Normally the loop exits promptly once
    /// the consumer sets `done`; this cap only matters if that never
    /// happens (i.e. the same regression `CONSUMER_FAILSAFE` guards
    /// against), so it just needs to stay strictly greater than
    /// `CONSUMER_FAILSAFE`.
    const PRODUCER_FAILSAFE_CAP: Duration = Duration::from_secs(60);

    /// Bound on the producers' raw channel in the two sustained-burst tests
    /// below (`std_mpsc::sync_channel`, which hands `debouncer_task` the same
    /// `Receiver` type as the unbounded `channel` production uses). Without a
    /// bound, a regressed/stalled consumer would let the no-sleep producer
    /// enqueue up to `PRODUCER_FAILSAFE_CAP` worth of events — memory
    /// exhaustion instead of a clean timeout. Backpressure does NOT weaken
    /// the saturation property: a full channel means events are always
    /// buffered ahead of the bridge, which is exactly what keeps the
    /// `biased` recv arm winning. If the whole pipeline stalls, the
    /// producer blocks in `send` (without re-checking its failsafe cap)
    /// rather than allocating; the consumer failsafe then fails the test,
    /// and the unwind closes the channel, which errors the blocked `send`
    /// and lets the producer thread exit.
    const PRODUCER_CHANNEL_BOUND: usize = 4096;

    /// Build a synthetic `notify` modify event for a single path (mirrors what
    /// the recommended watcher hands us for a content edit).
    fn modify_event(path: &Path) -> notify::Result<Event> {
        use notify::event::{DataChange, EventKind, ModifyKind};
        Ok(Event {
            kind: EventKind::Modify(ModifyKind::Data(DataChange::Content)),
            paths: vec![path.to_path_buf()],
            attrs: Default::default(),
        })
    }

    /// A continuous single-hot-file stream must flush MID-STREAM. Against the
    /// pre-fix loop the `recv` arm starves `tick` and the hot file never goes
    /// quiet, so nothing is emitted until the producer stops. The condition
    /// here — the first flush for `hot`, observed while the producer is
    /// still streaming (by construction, see the section header above) —
    /// makes that failure observable without any timing ratio.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sustained_hot_file_stream_flushes_mid_burst() {
        let hot = PathBuf::from("/synthetic/hot.txt");

        // Bounded: see `PRODUCER_CHANNEL_BOUND` — caps producer backlog
        // without weakening recv-arm saturation.
        let (raw_tx, raw_rx) =
            std_mpsc::sync_channel::<notify::Result<Event>>(PRODUCER_CHANNEL_BOUND);
        let (out_tx, mut out_rx) = mpsc::channel::<Change>(256);
        let (_shutdown_tx, shutdown_rx) = oneshot::channel();

        let debounce = Duration::from_millis(100);
        let task = tokio::spawn(debouncer_task(
            raw_rx,
            out_tx,
            debounce,
            shutdown_rx,
            Arc::new(Mutex::new(HashMap::new())),
        ));

        // Producer: hammer the SAME path as fast as the bounded bridge will
        // accept, until the consumer below sets `done` (its mid-burst proof
        // landed) or `PRODUCER_FAILSAFE_CAP` gives up. No sleep — keeping an
        // event always buffered is what makes the `biased` recv arm win
        // every `select!` and starve `tick`; that starvation IS the product
        // path under test (see the section header above), so do not add a
        // sleep here. `raw_tx` is moved in and dropped when the loop ends,
        // which closes the channel and lets the task exit cleanly.
        let done = Arc::new(AtomicBool::new(false));
        let producer_done = Arc::clone(&done);
        let producer_path = hot.clone();
        let producer = std::thread::spawn(move || {
            let started = Instant::now();
            while !producer_done.load(Ordering::Relaxed)
                && started.elapsed() < PRODUCER_FAILSAFE_CAP
            {
                if raw_tx.send(modify_event(&producer_path)).is_err() {
                    break; // debouncer task gone
                }
            }
        });

        // Must observe a flush for the hot file WHILE the producer is still
        // running — it only stops once we set `done` below (or the failsafe
        // cap is hit), so a pass here proves the forced flush fired
        // mid-stream BY CONSTRUCTION, not via a timing ratio.
        // `CONSUMER_FAILSAFE` is a give-up failsafe, not a proof deadline.
        let flushed = tokio::time::timeout(CONSUMER_FAILSAFE, async {
            while let Some(change) = out_rx.recv().await {
                if change.path == hot {
                    done.store(true, Ordering::Relaxed);
                    return true;
                }
            }
            false
        })
        .await
        .unwrap_or(false);

        assert!(
            flushed,
            "a continuously streamed hot file must flush mid-burst; the tick \
             arm was starved and/or the hot file livelocked (sub #1138)",
        );

        // Drop the receiver so the debouncer's next `out_tx.send` errors and the
        // task returns (which drops `raw_rx`, ending the producer's sends). Doing
        // this BEFORE awaiting avoids a deadlock where the task blocks on a full
        // outbound channel that nobody is draining.
        drop(out_rx);
        let _ = producer.join();
        let _ = task.await;
    }

    /// A continuous stream across MANY distinct paths must also drain mid-burst
    /// — exercising the `pending.len() >= MAX_PENDING_BEFORE_FORCED_FLUSH`
    /// branch (a `git checkout` of a huge tree), not just the elapsed-window
    /// branch. We keep the STRONGER condition here (≥50 distinct paths
    /// drained while the producer is still running, by construction) so this
    /// still clearly proves the forced-flush-on-size branch, not just any
    /// single flush.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sustained_many_paths_stream_drains_mid_burst() {
        // Bounded: see `PRODUCER_CHANNEL_BOUND` — caps producer backlog
        // without weakening recv-arm saturation.
        let (raw_tx, raw_rx) =
            std_mpsc::sync_channel::<notify::Result<Event>>(PRODUCER_CHANNEL_BOUND);
        let (out_tx, mut out_rx) = mpsc::channel::<Change>(256);
        let (_shutdown_tx, shutdown_rx) = oneshot::channel();

        let debounce = Duration::from_millis(100);
        let task = tokio::spawn(debouncer_task(
            raw_rx,
            out_tx,
            debounce,
            shutdown_rx,
            Arc::new(Mutex::new(HashMap::new())),
        ));

        // Producer: a flood of DISTINCT paths (like a bulk checkout) until the
        // consumer below sets `done` (its 50-path mid-burst proof landed) or
        // `PRODUCER_FAILSAFE_CAP` gives up. See the hot-file test above for
        // why the loop has no sleep.
        let done = Arc::new(AtomicBool::new(false));
        let producer_done = Arc::clone(&done);
        let producer = std::thread::spawn(move || {
            let started = Instant::now();
            let mut n: u64 = 0;
            while !producer_done.load(Ordering::Relaxed)
                && started.elapsed() < PRODUCER_FAILSAFE_CAP
            {
                let p = PathBuf::from(format!("/synthetic/tree/file_{n}.txt"));
                if raw_tx.send(modify_event(&p)).is_err() {
                    break;
                }
                n += 1;
            }
        });

        // Expect >=50 distinct emitted changes WHILE the producer is still
        // running — it only stops once we set `done` below (or the failsafe
        // cap is hit), so reaching 50 here proves `pending` is draining
        // under a continuous stream BY CONSTRUCTION, not via a timing ratio.
        // `CONSUMER_FAILSAFE` is a give-up failsafe, not a proof deadline.
        let drained = tokio::time::timeout(CONSUMER_FAILSAFE, async {
            let mut count = 0usize;
            while let Some(_change) = out_rx.recv().await {
                count += 1;
                if count >= 50 {
                    done.store(true, Ordering::Relaxed);
                    return count;
                }
            }
            count
        })
        .await
        .unwrap_or(0);

        assert!(
            drained >= 50,
            "a continuous many-path stream must drain mid-burst (got {drained} \
             changes); pending was starving `tick` (sub #1138)",
        );

        // See the note in the hot-file test: drop the receiver before awaiting
        // so the task can unwind instead of blocking on a full outbound channel.
        drop(out_rx);
        let _ = producer.join();
        let _ = task.await;
    }

    // =========================================================================
    // Part A (issue #1348) — deterministic coalescing / dedup / dispatch tests.
    //
    // These drive `debouncer_task` DIRECTLY through the same synthetic `raw_rx`
    // seam the two starvation tests above already use. No real `notify` watcher
    // and no dependence on OS event timing: we feed a fixed list of synthetic
    // events, then CLOSE the raw channel to force the deterministic
    // bridge-closed drain path (bridge closes → `bridge_rx.recv()` returns
    // `None` → every pending entry drains regardless of the quiet window).
    //
    // Determinism guarantee: the debounce is set to an hour, so NEITHER the
    // `tick` arm NOR the recv-arm forced flush (`now - last_drain >= debounce`
    // or `pending.len() >= 1024`) can fire within a test. The interval's
    // immediate first `tick` drains nothing (no entry is an hour old). So the
    // ONLY non-empty emission path is the channel-close drain, making the
    // emitted set a pure function of the fed events — exactly the Level-1 seam
    // #1348 asks for: coalescing/dedup proven in sub-second unit tests instead
    // of a 200s e2e harness. No refactor of production code was needed; this
    // seam already existed.
    // =========================================================================

    fn create_event(path: &Path) -> notify::Result<Event> {
        use notify::event::{CreateKind, EventKind};
        Ok(Event {
            kind: EventKind::Create(CreateKind::File),
            paths: vec![path.to_path_buf()],
            attrs: Default::default(),
        })
    }

    fn remove_event(path: &Path) -> notify::Result<Event> {
        use notify::event::{EventKind, RemoveKind};
        Ok(Event {
            kind: EventKind::Remove(RemoveKind::File),
            paths: vec![path.to_path_buf()],
            attrs: Default::default(),
        })
    }

    fn access_open_event(path: &Path) -> notify::Result<Event> {
        use notify::event::{AccessKind, AccessMode, EventKind};
        Ok(Event {
            kind: EventKind::Access(AccessKind::Open(AccessMode::Any)),
            paths: vec![path.to_path_buf()],
            attrs: Default::default(),
        })
    }

    fn access_close_write_event(path: &Path) -> notify::Result<Event> {
        use notify::event::{AccessKind, AccessMode, EventKind};
        Ok(Event {
            kind: EventKind::Access(AccessKind::Close(AccessMode::Write)),
            paths: vec![path.to_path_buf()],
            attrs: Default::default(),
        })
    }

    /// A single synthetic modify event carrying an arbitrary set of paths
    /// (notify delivers multi-path events for renames; an empty vec models the
    /// pathless events some backends emit).
    fn modify_event_with_paths(paths: Vec<PathBuf>) -> notify::Result<Event> {
        use notify::event::{EventKind, ModifyKind};
        Ok(Event {
            kind: EventKind::Modify(ModifyKind::Any),
            paths,
            attrs: Default::default(),
        })
    }

    /// Drive `debouncer_task` with a fixed list of synthetic raw events, then
    /// close the raw channel to force the deterministic bridge-closed drain,
    /// and collect every emitted `Change`. See the section header for why this is
    /// timing-independent. The 5s timeout is a failsafe against a regression
    /// that fails to flush/close — the normal path completes in microseconds
    /// once the channel is closed; it is NOT a fixed warmup wait.
    async fn drive(events: Vec<notify::Result<Event>>) -> Vec<Change> {
        let (raw_tx, raw_rx) = std_mpsc::channel::<notify::Result<Event>>();
        let (out_tx, mut out_rx) = mpsc::channel::<Change>(256);
        let (_shutdown_tx, shutdown_rx) = oneshot::channel();

        // One hour: no time-based flush can fire mid-test (see header).
        let debounce = Duration::from_secs(3600);
        let task = tokio::spawn(debouncer_task(
            raw_rx,
            out_tx,
            debounce,
            shutdown_rx,
            Arc::new(Mutex::new(HashMap::new())),
        ));

        for evt in events {
            raw_tx.send(evt).expect("feed synthetic event");
        }
        // Closing the raw channel is the flush trigger.
        drop(raw_tx);

        let mut collected = Vec::new();
        let drained = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(change) = out_rx.recv().await {
                collected.push(change);
            }
        })
        .await;
        assert!(
            drained.is_ok(),
            "debouncer_task must flush and close its output channel promptly \
             after the raw channel closes",
        );
        let _ = task.await;
        collected
    }

    /// Return the single collected change for `path`, asserting exactly one exists.
    fn one_for<'a>(changes: &'a [Change], path: &Path) -> &'a Change {
        let matches: Vec<&Change> = changes
            .iter()
            .filter(|c| c.path.as_path() == path)
            .collect();
        assert_eq!(
            matches.len(),
            1,
            "expected exactly one emitted change for {path:?}, got {changes:#?}",
        );
        matches[0]
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn coalesce_five_events_same_path_emits_once() {
        // The core debounce coalescing contract: N rapid events on ONE path
        // collapse to a single emission. A real file backs the path so the
        // flush-time existence reconciliation passes the kind through unchanged.
        let tmp = tempfile::tempdir().expect("tempdir");
        let p = tmp.path().join("hot.txt");
        std::fs::write(&p, b"x").expect("seed");
        let changes = drive(vec![
            modify_event(&p),
            modify_event(&p),
            modify_event(&p),
            modify_event(&p),
            modify_event(&p),
        ])
        .await;
        assert_eq!(changes.len(), 1, "5 events on one path must coalesce to 1");
        assert_eq!(one_for(&changes, &p).kind, ChangeKind::Modified);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn three_distinct_paths_each_emit_once() {
        // Distinct paths in one window batch out separately (one emit each).
        let tmp = tempfile::tempdir().expect("tempdir");
        let a = tmp.path().join("a.txt");
        let b = tmp.path().join("b.txt");
        let c = tmp.path().join("c.txt");
        for p in [&a, &b, &c] {
            std::fs::write(p, b"x").expect("seed");
        }
        let changes = drive(vec![modify_event(&a), modify_event(&b), modify_event(&c)]).await;
        assert_eq!(changes.len(), 3, "three distinct paths must each emit once");
        for p in [&a, &b, &c] {
            assert_eq!(one_for(&changes, p).kind, ChangeKind::Modified);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn interleaved_mixed_burst_coalesces_per_path() {
        // a×3, b×2, c×1 interleaved → exactly 3 emissions (one per path). Proves
        // per-path coalescing holds across an interleaved multi-path burst.
        let tmp = tempfile::tempdir().expect("tempdir");
        let a = tmp.path().join("a.txt");
        let b = tmp.path().join("b.txt");
        let c = tmp.path().join("c.txt");
        for p in [&a, &b, &c] {
            std::fs::write(p, b"x").expect("seed");
        }
        let changes = drive(vec![
            modify_event(&a),
            modify_event(&b),
            modify_event(&a),
            modify_event(&c),
            modify_event(&b),
            modify_event(&a),
        ])
        .await;
        assert_eq!(changes.len(), 3, "interleaved burst must coalesce per path");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn created_then_modified_same_path_emits_created() {
        // merge_kind's sticky-Created (#660) threaded through the task: a Create
        // followed by a Modify in one burst surfaces as Created so the watch-ADD
        // discovery hook fires. Proves the wiring, not just the pure helper.
        let tmp = tempfile::tempdir().expect("tempdir");
        let p = tmp.path().join("new.txt");
        std::fs::write(&p, b"x").expect("seed");
        let changes = drive(vec![create_event(&p), modify_event(&p)]).await;
        assert_eq!(changes.len(), 1);
        assert_eq!(one_for(&changes, &p).kind, ChangeKind::Created);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remove_then_create_same_path_emits_non_removed() {
        // git-restore shape (#823): Remove then Create on the same path must NOT
        // stay Removed. File exists at flush so reconciliation passes the merged
        // (non-Removed) kind through. Deterministic reproduction of a bug that
        // otherwise only surfaces in a real-FS e2e.
        let tmp = tempfile::tempdir().expect("tempdir");
        let p = tmp.path().join("restored.txt");
        std::fs::write(&p, b"x").expect("seed");
        let changes = drive(vec![remove_event(&p), create_event(&p)]).await;
        assert_eq!(changes.len(), 1);
        assert!(
            matches!(
                one_for(&changes, &p).kind,
                ChangeKind::Created | ChangeKind::Modified
            ),
            "remove+create must surface a non-Removed change",
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn modify_event_for_absent_path_downgrades_to_removed() {
        // resolve_emit_kind (#823 defense-in-depth) threaded through flush: a
        // Modify whose path is absent on disk is really a deletion → Removed.
        let tmp = tempfile::tempdir().expect("tempdir");
        let p = tmp.path().join("ghost.txt"); // never created
        let changes = drive(vec![modify_event(&p)]).await;
        assert_eq!(changes.len(), 1);
        assert_eq!(one_for(&changes, &p).kind, ChangeKind::Removed);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remove_event_for_present_path_upgrades_to_modified() {
        // A bare Remove for a path that exists at flush = a restore → Modified.
        let tmp = tempfile::tempdir().expect("tempdir");
        let p = tmp.path().join("present.txt");
        std::fs::write(&p, b"x").expect("seed");
        let changes = drive(vec![remove_event(&p)]).await;
        assert_eq!(changes.len(), 1);
        assert_eq!(one_for(&changes, &p).kind, ChangeKind::Modified);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pure_read_open_access_event_emits_nothing() {
        // classify() drops IN_OPEN so the inotify Access→tick churn loop can't
        // form; proven at the task level (zero emissions from a read-only event).
        let p = PathBuf::from("/synthetic/opened.txt");
        let changes = drive(vec![access_open_event(&p)]).await;
        assert!(
            changes.is_empty(),
            "pure-read Open access must emit nothing, got {changes:#?}",
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn access_close_write_event_emits_modified() {
        // IN_CLOSE_WRITE is a completed write → Modified (not dropped like the
        // pure-read Access variants).
        let tmp = tempfile::tempdir().expect("tempdir");
        let p = tmp.path().join("written.txt");
        std::fs::write(&p, b"x").expect("seed");
        let changes = drive(vec![access_close_write_event(&p)]).await;
        assert_eq!(changes.len(), 1);
        assert_eq!(one_for(&changes, &p).kind, ChangeKind::Modified);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remove_event_for_absent_path_emits_removed() {
        // Control case for the two reconciliation tests above: a genuine
        // deletion (Remove + absent) stays Removed.
        let tmp = tempfile::tempdir().expect("tempdir");
        let p = tmp.path().join("deleted.txt"); // never created
        let changes = drive(vec![remove_event(&p)]).await;
        assert_eq!(changes.len(), 1);
        assert_eq!(one_for(&changes, &p).kind, ChangeKind::Removed);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn single_event_multiple_paths_fans_out_per_path() {
        // notify can carry >1 path in one Event (a rename delivers from+to). The
        // `for path in evt.paths` loop must coalesce each path independently.
        let tmp = tempfile::tempdir().expect("tempdir");
        let a = tmp.path().join("from.txt");
        let b = tmp.path().join("to.txt");
        for p in [&a, &b] {
            std::fs::write(p, b"x").expect("seed");
        }
        let changes = drive(vec![modify_event_with_paths(vec![a.clone(), b.clone()])]).await;
        assert_eq!(changes.len(), 2, "a 2-path event must fan out to 2 changes");
        one_for(&changes, &a);
        one_for(&changes, &b);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn notify_error_event_is_skipped_valid_event_still_emits() {
        // The `Err(_) => warn` arm must not abort the loop: a valid event after
        // an error event is still delivered.
        let tmp = tempfile::tempdir().expect("tempdir");
        let p = tmp.path().join("ok.txt");
        std::fs::write(&p, b"x").expect("seed");
        let changes = drive(vec![
            Err(notify::Error::generic("synthetic watcher error")),
            modify_event(&p),
        ])
        .await;
        assert_eq!(changes.len(), 1);
        assert_eq!(one_for(&changes, &p).kind, ChangeKind::Modified);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn event_with_no_paths_emits_nothing() {
        // A pathless event (some backends emit these) is a safe no-op: the
        // `for path in evt.paths` loop runs zero times.
        let changes = drive(vec![modify_event_with_paths(vec![])]).await;
        assert!(
            changes.is_empty(),
            "pathless event must emit nothing, got {changes:#?}",
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn created_then_removed_same_path_emits_removed_when_absent() {
        // Create then Remove in one burst, path absent at flush → deletion.
        // Distinct from the remove-then-create restore shape above.
        let tmp = tempfile::tempdir().expect("tempdir");
        let p = tmp.path().join("ephemeral.txt"); // never created on disk
        let changes = drive(vec![create_event(&p), remove_event(&p)]).await;
        assert_eq!(changes.len(), 1);
        assert_eq!(one_for(&changes, &p).kind, ChangeKind::Removed);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn created_then_two_modifies_stays_created() {
        // The module docs note a Create is followed by "one or more Modify"
        // events; sticky-Created must survive MULTIPLE modifies, not just one.
        let tmp = tempfile::tempdir().expect("tempdir");
        let p = tmp.path().join("multi.txt");
        std::fs::write(&p, b"x").expect("seed");
        let changes = drive(vec![create_event(&p), modify_event(&p), modify_event(&p)]).await;
        assert_eq!(changes.len(), 1);
        assert_eq!(one_for(&changes, &p).kind, ChangeKind::Created);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn distinct_paths_distinct_kinds_are_preserved() {
        // Per-path pending state is independent: Create(a)/Modify(b)/Remove(c)
        // emit Created/Modified/Removed respectively — no cross-contamination.
        let tmp = tempfile::tempdir().expect("tempdir");
        let a = tmp.path().join("created.txt");
        let b = tmp.path().join("modified.txt");
        let c = tmp.path().join("removed.txt"); // absent → genuine deletion
        std::fs::write(&a, b"x").expect("seed");
        std::fs::write(&b, b"x").expect("seed");
        let changes = drive(vec![create_event(&a), modify_event(&b), remove_event(&c)]).await;
        assert_eq!(changes.len(), 3);
        assert_eq!(one_for(&changes, &a).kind, ChangeKind::Created);
        assert_eq!(one_for(&changes, &b).kind, ChangeKind::Modified);
        assert_eq!(one_for(&changes, &c).kind, ChangeKind::Removed);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn interleaved_two_files_preserve_independent_created_state() {
        // Interleaving Create/Modify bursts for two brand-new files must keep
        // BOTH Created — proving per-path merge state does not leak across paths
        // even when the two bursts are woven together.
        let tmp = tempfile::tempdir().expect("tempdir");
        let a = tmp.path().join("a_new.txt");
        let b = tmp.path().join("b_new.txt");
        std::fs::write(&a, b"x").expect("seed");
        std::fs::write(&b, b"x").expect("seed");
        let changes = drive(vec![
            create_event(&a),
            create_event(&b),
            modify_event(&a),
            modify_event(&b),
            modify_event(&a),
        ])
        .await;
        assert_eq!(changes.len(), 2);
        assert_eq!(one_for(&changes, &a).kind, ChangeKind::Created);
        assert_eq!(one_for(&changes, &b).kind, ChangeKind::Created);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn error_only_stream_emits_nothing_and_closes() {
        // An error-only event stream must not emit phantom changes and must
        // still close its output channel (the `drive` drain returns, not times out).
        let changes = drive(vec![
            Err(notify::Error::generic("boom one")),
            Err(notify::Error::generic("boom two")),
        ])
        .await;
        assert!(
            changes.is_empty(),
            "error-only stream must emit nothing, got {changes:#?}",
        );
    }

    // ---------------------------------------------------------------------------
    // Recursive-dir delivery filter (`RecursiveDirFilterCore::suppresses`) —
    // issue #1801. Pure Level-1 checks of the component-matching and
    // exemption rules; the observable-delivery coverage (what actually
    // reaches the debounced receiver) lives in tests/recursive_dirs.rs.
    // ---------------------------------------------------------------------------

    fn filter_with(roots: &[&str], skips: &[&str]) -> RecursiveDirFilterCore {
        RecursiveDirFilterCore {
            active_roots: roots.iter().map(|r| PathBuf::from(*r)).collect(),
            skip_names: skips.iter().map(|s| OsString::from(*s)).collect(),
            boot_roots: BTreeSet::new(),
            ..Default::default()
        }
    }

    #[test]
    fn package_root_traversal_keeps_its_dist_and_node_modules_live() {
        let deps = SharedPathSet::default();
        let mut filter = filter_with(
            &["/proj/packages/ui", "/proj/lib/mirror"],
            &["dist", "node_modules", "target"],
        );
        filter.traversal_roots = BTreeSet::from([PathBuf::from("/proj/packages/ui")]);
        filter.traversal_names = ["dist", "node_modules"].map(OsString::from).into();

        assert!(!filter.suppresses(Path::new("/proj/packages/ui/dist/view.js"), &deps));
        assert!(!filter.suppresses(
            Path::new("/proj/packages/ui/node_modules/dep/dist/a.js"),
            &deps
        ));
        assert!(
            filter.suppresses(Path::new("/proj/packages/ui/target/out.js"), &deps),
            "only the traversed names are exempt"
        );
        assert!(
            filter.suppresses(Path::new("/proj/lib/mirror/dist/view.js"), &deps),
            "a mirror root keeps pruning dist"
        );
    }

    #[test]
    fn unfiltered_roots_keep_every_skip_name_live() {
        let deps = SharedPathSet::default();
        let mut filter = filter_with(&["/proj/lib"], &["dist", "node_modules"]);
        filter.unfiltered_roots = BTreeSet::from([PathBuf::from("/proj/lib/plugin-data")]);
        assert!(!filter.suppresses(Path::new("/proj/lib/plugin-data/dist/a.json"), &deps));
        assert!(!filter.suppresses(
            Path::new("/proj/lib/plugin-data/x/node_modules/b.json"),
            &deps
        ));
        assert!(
            filter.suppresses(Path::new("/proj/lib/other/dist/a.json"), &deps),
            "other synced roots keep their skip names"
        );
    }

    #[test]
    fn css_root_nested_under_a_plugin_root_keeps_its_skip_names() {
        let deps = SharedPathSet::default();
        let mut filter = filter_with(&["/proj"], &["dist", "node_modules"]);
        filter.unfiltered_roots = BTreeSet::from([PathBuf::from("/proj")]);
        filter.filtered_roots = BTreeSet::from([PathBuf::from("/proj/src/styles")]);
        assert!(
            filter.suppresses(Path::new("/proj/src/styles/node_modules/a.css"), &deps),
            "the nested CSS root's skip dir stays suppressed"
        );
        assert!(filter.suppresses(Path::new("/proj/src/styles/x/dist/b.css"), &deps));
        assert!(!filter.suppresses(Path::new("/proj/src/styles/a.css"), &deps));
        assert!(
            !filter.suppresses(Path::new("/proj/node_modules/pkg/data.json"), &deps),
            "paths covered only by the plugin root are delivered"
        );
        assert!(!filter.suppresses(Path::new("/proj/src/dist/c.json"), &deps));
    }

    #[test]
    fn plugin_root_nested_under_a_css_root_stays_unfiltered_after_sync() {
        let deps = SharedPathSet::default();
        let mut filter = filter_with(&["/proj/lib"], &["dist"]);
        filter.unfiltered_roots = BTreeSet::from([PathBuf::from("/proj/lib/plugin-data")]);
        filter.filtered_roots = BTreeSet::from([PathBuf::from("/proj/lib")]);
        assert!(!filter.suppresses(Path::new("/proj/lib/plugin-data/dist/a.json"), &deps));
        assert!(filter.suppresses(Path::new("/proj/lib/other/dist/a.json"), &deps));
    }

    #[test]
    fn exact_file_filter_preserves_other_watch_claims() {
        let deps = SharedPathSet::default();
        deps.extend([PathBuf::from("/proj")]);
        let mut filter = RecursiveDirFilterCore {
            exact_file_parents: BTreeSet::from([PathBuf::from("/proj")]),
            exact_files: BTreeSet::from([PathBuf::from("/proj/config.json")]),
            ..Default::default()
        };
        assert!(!filter.suppresses(Path::new("/proj/config.json"), &deps));
        assert!(filter.suppresses(Path::new("/proj/unrelated.json"), &deps));
        assert!(filter.suppresses(Path::new("/proj"), &deps));
        filter.boot_roots.insert(PathBuf::from("/proj/src"));
        assert!(!filter.suppresses(Path::new("/proj/src"), &deps));
        filter.active_roots.insert(PathBuf::from("/proj"));
        filter.skip_names.insert(OsString::from("dist"));
        assert!(!filter.suppresses(Path::new("/proj/unrelated.json"), &deps));
        assert!(filter.suppresses(Path::new("/proj/dist"), &deps));
        filter.active_roots.clear();
        assert!(filter.suppresses(Path::new("/proj/unrelated.json"), &deps));
        // A later broad dependency registration must retain its old delivery.
        filter.exact_file_parents.clear();
        assert!(!filter.suppresses(Path::new("/proj/unrelated.json"), &deps));
    }

    #[tokio::test]
    async fn exact_file_options_replace_inode_watch_and_dedupe_parent() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let existing = root.join("config.json");
        let missing = root.join("config.ts");
        std::fs::write(&existing, "one").unwrap();
        let (mut watcher, mut rx) = Watcher::start_with_options(
            &root,
            ["config.json", "config.ts"],
            [&existing],
            WatchOptions::default().with_exact_files([existing.clone(), missing.clone()]),
        )
        .unwrap();
        assert!(
            watcher.watched_recursive_roots.is_empty(),
            "exact file must not keep an inode watch"
        );
        assert_eq!(watcher.dependency_dir_registrations.len(), 1);
        assert!(watcher.watch_exact_files([&existing, &missing]).is_empty());
        let marker = existing.clone();
        let live = zfb_test_utils::watcher_live_handshake(
            zfb_test_utils::HandshakeOpts::new(Duration::from_secs(10)),
            move |i| std::fs::write(&marker, format!("ready-{i}")).unwrap(),
            || loop {
                match rx.try_recv() {
                    Ok(event) if event.path == existing => return true,
                    Ok(_) => {}
                    Err(_) => return false,
                }
            },
        )
        .await;
        assert!(live.live);
        std::fs::write(root.join("unrelated.json"), "noise").unwrap();
        std::fs::write(&existing, "final").unwrap();
        let observed = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            observed.path, existing,
            "unrelated root event must be filtered"
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(200), rx.recv())
                .await
                .is_err(),
            "one existing-file write must not create duplicate or unrelated events"
        );
        watcher.shutdown().await;
    }

    #[tokio::test]
    async fn exact_file_parent_survives_recursive_retirement_and_broad_claims() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let exact = root.join("config.json");
        let (mut watcher, _rx) = Watcher::start_with_options(
            &root,
            std::iter::empty::<&str>(),
            std::iter::empty::<&Path>(),
            WatchOptions::default().with_exact_files([exact.clone()]),
        )
        .unwrap();
        assert_eq!(watcher.dependency_dir_registrations.len(), 1);
        watcher.sync_recursive_dir_watches([root.clone()], std::iter::empty::<&str>());
        watcher
            .sync_recursive_dir_watches(std::iter::empty::<PathBuf>(), std::iter::empty::<&str>());
        assert!(watcher.watched_dependency_dirs.contains(&root));
        assert!(lock_ignoring_poison(&watcher.recursive_dir_filter)
            .suppresses(&root.join("other.json"), &watcher.watched_dependency_dirs));
        assert!(watcher
            .watch_additional_files([root.join("other.json")])
            .is_empty());
        assert!(!lock_ignoring_poison(&watcher.recursive_dir_filter)
            .suppresses(&root.join("other.json"), &watcher.watched_dependency_dirs));
        assert!(watcher.watch_exact_files([exact]).is_empty());
        assert!(!lock_ignoring_poison(&watcher.recursive_dir_filter)
            .suppresses(&root.join("other.json"), &watcher.watched_dependency_dirs));
        watcher.shutdown().await;
    }

    #[test]
    fn filter_matches_exact_components_at_any_depth() {
        let deps = SharedPathSet::default();
        let f = filter_with(&["/ws/sib"], &["dist", "node_modules"]);
        // Depth 1 and deep below the root are both suppressed.
        assert!(f.suppresses(Path::new("/ws/sib/dist/x.css"), &deps));
        assert!(f.suppresses(Path::new("/ws/sib/a/b/node_modules/pkg/y.js"), &deps));
        // Near-names must NOT match: component equality, never substring.
        assert!(!f.suppresses(Path::new("/ws/sib/distress/x.css"), &deps));
        assert!(!f.suppresses(Path::new("/ws/sib/my-dist/x.css"), &deps));
        // Allowed content and paths outside every active root pass.
        assert!(!f.suppresses(Path::new("/ws/sib/src/x.css"), &deps));
        assert!(!f.suppresses(Path::new("/elsewhere/dist/x.css"), &deps));
        // The root's OWN name is not a component below the root.
        let g = filter_with(&["/ws/dist"], &["dist"]);
        assert!(!g.suppresses(Path::new("/ws/dist/x.css"), &deps));
    }

    #[test]
    fn filter_exempts_boot_roots_and_dependency_dirs() {
        // The superset invariant: suppression may only remove events that
        // EXCLUSIVELY the synced-root registrations could have produced.
        let deps = SharedPathSet::default();
        deps.extend([PathBuf::from("/ws/sib/dist/lib")]);
        let mut f = filter_with(&["/ws"], &["dist"]);
        f.boot_roots.insert(PathBuf::from("/ws/app/pages"));
        // Under a boot root → never suppressed even though `dist` appears.
        assert!(!f.suppresses(Path::new("/ws/app/pages/dist/page.mdx"), &deps));
        // A dependency dir itself and its DIRECT children are exempt —
        // exactly the delivery its non-recursive watch provides.
        assert!(!f.suppresses(Path::new("/ws/sib/dist/lib"), &deps));
        assert!(!f.suppresses(Path::new("/ws/sib/dist/lib/helper.ts"), &deps));
        // Grandchildren were never delivered by a non-recursive parent
        // watch, so they stay suppressed.
        assert!(f.suppresses(Path::new("/ws/sib/dist/lib/deep/helper.ts"), &deps));
        // Unrelated skip-dir traffic is still suppressed.
        assert!(f.suppresses(Path::new("/ws/sib/dist/other.css"), &deps));
    }

    #[test]
    fn filter_with_no_roots_or_no_names_passes_everything() {
        let deps = SharedPathSet::default();
        let empty_roots = filter_with(&[], &["dist"]);
        assert!(!empty_roots.suppresses(Path::new("/ws/sib/dist/x.css"), &deps));
        let empty_names = filter_with(&["/ws/sib"], &[]);
        assert!(!empty_names.suppresses(Path::new("/ws/sib/dist/x.css"), &deps));
    }
}
