//! Signals for `zfb dev` process tests that replace fixed waits.
//!
//! Two test-only seams in the dev binary, both inert unless their variable
//! is set:
//!
//! - **Tick log** ([`TICK_LOG_ENV`]): the orchestrator prints
//!   `[zfb-test] tick start:` (tab-separated changed paths) and
//!   `[zfb-test] tick end` around every dispatched tick, and the dev command
//!   prints `[zfb-test] broadcast: <names>` for every batch of reload events
//!   it hands to the SSE broadcast. Ticks run one after another, so a
//!   *fence* — an unrelated edit whose tick end has been observed — proves
//!   every earlier change has been processed and every earlier broadcast
//!   sent. That replaces "wait until nothing happens for N ms". Where a test
//!   only needs to settle and an extra edit would disturb what it measures,
//!   [`wait_for_dev_idle`] waits for the orchestrator's `[zfb-test] idle`
//!   marker instead (printed when it is about to wait on an empty channel).
//! - **Release files** ([`ReleaseBarrier`]): a boot phase prints
//!   `<phase> waiting for test release` and blocks until a test-owned file
//!   exists. That replaces "the phase sleeps N ms; act inside the window".
//!
//! Every wait here has a deadline and returns an error when the signal never
//! arrives, so a barrier that never opens fails instead of passing silently.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Environment variable that turns the tick log on in `zfb dev`.
pub const TICK_LOG_ENV: &str = "ZFB_DEV_TEST_TICK_LOG";

const TICK_START: &str = "[zfb-test] tick start:";
const TICK_END: &str = "[zfb-test] tick end";
const BROADCAST: &str = "[zfb-test] broadcast:";
const IDLE: &str = "[zfb-test] idle";
const POLL: Duration = Duration::from_millis(20);

/// One orchestrator tick reconstructed from the tick log.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DevTick {
    /// Paths the tick was dispatched with.
    pub paths: Vec<PathBuf>,
    /// Reload event names broadcast while the tick ran, in send order.
    pub broadcast: Vec<String>,
    /// Whether the tick's end marker has been printed.
    pub finished: bool,
    /// Byte offset of the tick's start marker line in the log.
    pub start_offset: usize,
    /// Byte offset just past the tick's end marker line, once finished.
    pub end_offset: Option<usize>,
}

impl DevTick {
    /// Whether any dispatched path has this file name.
    pub fn mentions(&self, file_name: &str) -> bool {
        self.paths
            .iter()
            .any(|path| path.file_name().is_some_and(|name| name == file_name))
    }

    /// Number of `page` events this tick broadcast.
    pub fn page_events(&self) -> usize {
        self.broadcast.iter().filter(|name| *name == "page").count()
    }
}

/// Reads a log file, treating a missing or unreadable file as empty.
pub fn read_log(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// Parses the ticks whose start marker lies in complete lines of
/// `log[from..]`. Broadcast and end markers outside a started tick (the boot
/// outcome, or a tick already running at `from`) are ignored.
pub fn parse_dev_ticks(log: &str, from: usize) -> Vec<DevTick> {
    let mut ticks: Vec<DevTick> = Vec::new();
    let Some(suffix) = log.get(from..) else {
        return ticks;
    };
    let mut offset = from;
    for raw in suffix.split_inclusive('\n') {
        if !raw.ends_with('\n') {
            break;
        }
        let line_start = offset;
        offset += raw.len();
        let line = raw.trim_end_matches(['\n', '\r']);
        if let Some(rest) = line.strip_prefix(TICK_START) {
            ticks.push(DevTick {
                paths: rest
                    .split('\t')
                    .filter(|path| !path.is_empty())
                    .map(PathBuf::from)
                    .collect(),
                start_offset: line_start,
                ..DevTick::default()
            });
        } else if let Some(rest) = line.strip_prefix(BROADCAST) {
            if let Some(tick) = ticks.last_mut().filter(|tick| !tick.finished) {
                tick.broadcast.extend(
                    rest.trim()
                        .split(',')
                        .filter(|name| !name.is_empty())
                        .map(str::to_string),
                );
            }
        } else if line == TICK_END {
            if let Some(tick) = ticks.last_mut().filter(|tick| !tick.finished) {
                tick.finished = true;
                tick.end_offset = Some(offset);
            }
        }
    }
    ticks
}

/// Every reload event name broadcast in the complete lines of
/// `log[from..to]`, in send order — inside ticks or not (the boot outcome
/// is broadcast outside any tick). An SSE subscription opened before byte
/// `from` was written receives exactly these events, in this order.
pub fn broadcasts_between(log: &str, from: usize, to: usize) -> Vec<String> {
    let Some(span) = log.get(from..to.min(log.len())) else {
        return Vec::new();
    };
    span.split_inclusive('\n')
        .filter(|line| line.ends_with('\n'))
        .filter_map(|line| line.trim_end_matches(['\n', '\r']).strip_prefix(BROADCAST))
        .flat_map(|rest| {
            rest.trim()
                .split(',')
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Waits until a finished tick that mentions `file_name` starts after byte
/// `from` of the log at `log_path`. Returns every tick parsed from `from`
/// through that one.
pub async fn wait_for_dev_tick(
    log_path: &Path,
    from: usize,
    file_name: &str,
    deadline: Duration,
) -> Result<Vec<DevTick>, String> {
    let started = Instant::now();
    loop {
        let mut ticks = parse_dev_ticks(&read_log(log_path), from);
        if let Some(index) = ticks
            .iter()
            .position(|tick| tick.finished && tick.mentions(file_name))
        {
            ticks.truncate(index + 1);
            return Ok(ticks);
        }
        if started.elapsed() >= deadline {
            return Err(format!(
                "no finished `{TICK_START}` tick mentioning {file_name:?} after stderr byte \
                 {from} within {}s (is {TICK_LOG_ENV}=1 set?); ticks seen: {ticks:?}",
                deadline.as_secs_f32(),
            ));
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Waits until the orchestrator's most recent tick-log marker in the log at
/// `log_path` is `[zfb-test] idle`: no tick is running and its change
/// channel was empty when it last went to wait. Changes still inside the
/// watcher's debounce window are not visible to this check, so do not call
/// it right after your own write: wait for that write's tick first with
/// [`wait_for_dev_tick`], or use [`wait_for_dev_tick_then_idle`].
pub async fn wait_for_dev_idle(log_path: &Path, deadline: Duration) -> Result<(), String> {
    let started = Instant::now();
    loop {
        let log = read_log(log_path);
        let last = log
            .split_inclusive('\n')
            .filter(|line| line.ends_with('\n'))
            .map(|line| line.trim_end_matches(['\n', '\r']))
            .rfind(|line| line.starts_with(TICK_START) || *line == TICK_END || *line == IDLE);
        if last == Some(IDLE) {
            return Ok(());
        }
        if started.elapsed() >= deadline {
            return Err(format!(
                "the dev orchestrator did not go idle within {}s (is {TICK_LOG_ENV}=1 set?); \
                 last tick-log marker: {last:?}",
                deadline.as_secs_f32()
            ));
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Waits until a finished tick that mentions `file_name` starts after byte
/// `from` of the log at `log_path`, then until the orchestrator is idle.
/// Take `from` before writing the file, so the write is observed before
/// the idle check can pass. Both waits share `deadline`.
pub async fn wait_for_dev_tick_then_idle(
    log_path: &Path,
    from: usize,
    file_name: &str,
    deadline: Duration,
) -> Result<(), String> {
    let started = Instant::now();
    wait_for_dev_tick(log_path, from, file_name, deadline).await?;
    wait_for_dev_idle(log_path, deadline.saturating_sub(started.elapsed())).await
}

/// Writes `contents` to `sentinel` and waits for the tick that carries it to
/// finish. Because ticks run one after another, every change queued before
/// the write has been processed — and every earlier broadcast sent — once
/// this returns. Returns the ticks from just before the write through the
/// sentinel's tick (the last element).
pub async fn fence_dev_ticks(
    log_path: &Path,
    sentinel: &Path,
    contents: &str,
    deadline: Duration,
) -> Result<Vec<DevTick>, String> {
    let file_name = sentinel
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("sentinel {} has no UTF-8 file name", sentinel.display()))?
        .to_string();
    let from = read_log(log_path).len();
    std::fs::write(sentinel, contents)
        .map_err(|error| format!("write fence sentinel {}: {error}", sentinel.display()))?;
    wait_for_dev_tick(log_path, from, &file_name, deadline).await
}

/// What one edit broadcast, bounded by a fence instead of a quiet window.
#[derive(Debug, Clone)]
pub struct FencedEdit {
    /// Events broadcast after `from` and before the fence tick started: the
    /// edit's own tick plus anything else that ran before the fence.
    pub edit_events: Vec<String>,
    /// Every event the subscription received through the fence tick
    /// (equal to the broadcast record, or this returns an error).
    pub wire: Vec<String>,
    /// The fence tick.
    pub fence: DevTick,
}

/// Bounds the SSE traffic of an edit already written after byte `from` of
/// the log: waits for the edit's tick (mentioning `edit_file_name`) to
/// finish, fences with `sentinel`, then reads `sse` — opened before `from`
/// was taken — until it has received every event broadcast through the
/// fence tick and checks that it received exactly those. A duplicate event
/// for the edit therefore lands in `edit_events` (ticks are serial), and a
/// late duplicate that coalesced into the fence tick fails the
/// sentinel-only check, without waiting out a quiet window. Page and css
/// payloads are indistinguishable on the wire, so the wire check reads a
/// prefix of `expected.len()` events: it catches a missing or reordered
/// event, while an extra send must go through the logged broadcast sites
/// (every `ReloadEvent` send in `zfb dev` does) to be counted.
pub async fn observe_fenced_edit(
    log_path: &Path,
    sse: reqwest::Response,
    from: usize,
    edit_file_name: &str,
    sentinel: &Path,
    sentinel_contents: &str,
    deadline: Duration,
) -> Result<FencedEdit, String> {
    wait_for_dev_tick(log_path, from, edit_file_name, deadline).await?;
    let fence = fence_dev_ticks(log_path, sentinel, sentinel_contents, deadline)
        .await?
        .pop()
        .expect("fence_dev_ticks returns the fence tick last");
    if fence.paths.len() != 1 {
        return Err(format!(
            "the fence tick carried more than its sentinel, so a late change may have \
             coalesced into it: {:?}",
            fence.paths
        ));
    }
    let fence_end = fence.end_offset.expect("a returned fence tick is finished");
    let log = read_log(log_path);
    let expected = broadcasts_between(&log, from, fence_end);
    let edit_events = broadcasts_between(&log, from, fence.start_offset);
    let wire =
        collect_sse_events_until(sse, deadline, |events| events.len() >= expected.len()).await?;
    if wire != expected {
        return Err(format!(
            "SSE subscription received {wire:?} but the dev server broadcast {expected:?} \
             through the fence tick"
        ));
    }
    Ok(FencedEdit {
        edit_events,
        wire,
        fence,
    })
}

/// Waits until the log at `log_path` contains a complete line equal to
/// `line`.
pub async fn wait_for_log_line(
    log_path: &Path,
    line: &str,
    deadline: Duration,
) -> Result<(), String> {
    let started = Instant::now();
    loop {
        if read_log(log_path)
            .split_inclusive('\n')
            .any(|candidate| candidate.ends_with('\n') && candidate.trim_end() == line)
        {
            return Ok(());
        }
        if started.elapsed() >= deadline {
            return Err(format!(
                "log line {line:?} did not appear within {}s",
                deadline.as_secs_f32()
            ));
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Reads SSE `event:` names from one subscription until `done` accepts the
/// names seen so far, the stream ends, or `deadline` passes (an error).
/// Keepalive comments never count as events.
pub async fn collect_sse_events_until(
    mut resp: reqwest::Response,
    deadline: Duration,
    mut done: impl FnMut(&[String]) -> bool,
) -> Result<Vec<String>, String> {
    let started = Instant::now();
    let mut buf = Vec::<u8>::new();
    let mut decoded_up_to = 0usize;
    let mut pending_line = String::new();
    let mut events: Vec<String> = Vec::new();
    while !done(&events) {
        let remaining = deadline.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(format!(
                "SSE events did not complete within {}s; received {events:?}",
                deadline.as_secs_f32()
            ));
        }
        let chunk = match tokio::time::timeout(remaining, resp.chunk()).await {
            Ok(Ok(Some(bytes))) => bytes,
            Ok(Ok(None)) => {
                return Err(format!("SSE stream ended early; received {events:?}"));
            }
            Ok(Err(error)) => return Err(format!("read SSE stream: {error}; received {events:?}")),
            Err(_) => continue,
        };
        buf.extend_from_slice(&chunk);
        let (decoded, next) = crate::decode_utf8_incremental(&buf, decoded_up_to);
        decoded_up_to = next;
        pending_line.push_str(&decoded);
        while let Some(newline) = pending_line.find('\n') {
            let line: String = pending_line.drain(..=newline).collect();
            if let Some(name) = line.trim_end_matches(['\n', '\r']).strip_prefix("event:") {
                let name = name.trim();
                if !name.is_empty() {
                    events.push(name.to_string());
                }
            }
        }
    }
    Ok(events)
}

/// A test-owned release file for one of the dev binary's
/// `ZFB_DEV_TEST_*_RELEASE_FILE` phase barriers.
#[derive(Debug)]
pub struct ReleaseBarrier {
    var: &'static str,
    phase: &'static str,
    path: PathBuf,
}

impl ReleaseBarrier {
    /// A barrier for `var` whose hold prints `<phase> waiting for test
    /// release`. The file lives in `dir`, which must be outside the watched
    /// project so releasing it is not itself a watcher event.
    pub fn new(dir: &Path, var: &'static str, phase: &'static str) -> Self {
        let path = dir.join(format!("{}.release", var.to_ascii_lowercase()));
        Self { var, phase, path }
    }

    /// The `(variable, value)` pair to pass to the dev process.
    pub fn env(&self) -> (&'static str, &str) {
        (
            self.var,
            self.path.to_str().expect("UTF-8 release file path"),
        )
    }

    /// Waits until the dev process reports that it is held at this barrier.
    pub async fn wait_until_held(&self, log_path: &Path, deadline: Duration) -> Result<(), String> {
        let line = format!("{} waiting for test release", self.phase);
        wait_for_log_line(log_path, &line, deadline).await
    }

    /// Opens the barrier.
    pub fn release(&self) {
        std::fs::write(&self.path, "")
            .unwrap_or_else(|error| panic!("create {}: {error}", self.path.display()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_collect_paths_broadcasts_and_end_markers() {
        let log = "[zfb-test] broadcast: page\n\
                   [zfb-test] tick start:\t/p/content/a.mdx\t/p/content/b.mdx\n\
                   [zfb-timing] something else\n\
                   [zfb-test] broadcast: page,css\n\
                   [zfb-test] tick end\n\
                   [zfb-test] tick start:\t/p/content/__warmup.mdx\n\
                   [zfb-test] broadcast: \n";
        let ticks = parse_dev_ticks(log, 0);
        assert_eq!(ticks.len(), 2);
        assert!(ticks[0].mentions("a.mdx") && ticks[0].mentions("b.mdx"));
        assert_eq!(ticks[0].broadcast, ["page", "css"]);
        assert_eq!(ticks[0].page_events(), 1);
        assert!(ticks[0].finished);
        assert!(ticks[1].mentions("__warmup.mdx"));
        assert!(ticks[1].broadcast.is_empty());
        assert!(!ticks[1].finished);
    }

    #[test]
    fn ticks_ignore_partial_lines_and_markers_before_the_offset() {
        let before = "[zfb-test] tick start:\t/p/a.mdx\n";
        let log = format!(
            "{before}[zfb-test] broadcast: page\n[zfb-test] tick end\n[zfb-test] tick start:\t/p/b"
        );
        let ticks = parse_dev_ticks(&log, before.len());
        assert!(ticks.is_empty(), "{ticks:?}");
        assert!(parse_dev_ticks(&log, log.len() + 1).is_empty());
    }

    #[test]
    fn offsets_bound_broadcasts_inside_and_outside_ticks() {
        let boot = "[zfb-test] broadcast: page\n";
        let tick = "[zfb-test] tick start:\t/p/a.mdx\n[zfb-test] broadcast: page,css\n";
        let end = "[zfb-test] tick end\n";
        let log = format!("{boot}{tick}{end}[zfb-test] broadcast: islands\n");
        let ticks = parse_dev_ticks(&log, 0);
        assert_eq!(ticks[0].start_offset, boot.len());
        let tick_end = ticks[0].end_offset.expect("finished");
        assert_eq!(tick_end, boot.len() + tick.len() + end.len());
        assert_eq!(
            broadcasts_between(&log, 0, tick_end),
            ["page", "page", "css"]
        );
        assert_eq!(
            broadcasts_between(&log, boot.len(), log.len()),
            ["page", "css", "islands"]
        );
        assert_eq!(broadcasts_between(&log, 0, ticks[0].start_offset), ["page"]);
    }

    #[test]
    fn a_tick_name_match_is_by_file_name_not_substring() {
        let tick = DevTick {
            paths: vec![PathBuf::from("/p/not-alpha.mdx")],
            ..DevTick::default()
        };
        assert!(!tick.mentions("alpha.mdx"));
    }

    #[tokio::test]
    async fn idle_requires_the_idle_marker_after_the_last_tick() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = dir.path().join("stderr.log");
        std::fs::write(
            &log,
            "[zfb-test] idle\n[zfb-test] tick start:\t/p/a.mdx\n[zfb-test] tick end\n",
        )
        .expect("write log");
        let error = wait_for_dev_idle(&log, Duration::from_millis(100))
            .await
            .expect_err("a finished tick without a later idle marker is not idle");
        assert!(error.contains("tick end"), "{error}");
        let mut text = read_log(&log);
        text.push_str("[zfb-test] idle\n[zfb-timing] unrelated\n");
        std::fs::write(&log, text).expect("append log");
        wait_for_dev_idle(&log, Duration::from_secs(10))
            .await
            .expect("idle after the tick");
    }

    #[tokio::test]
    async fn wait_for_dev_tick_times_out_without_a_finished_tick() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = dir.path().join("stderr.log");
        std::fs::write(&log, "[zfb-test] tick start:\t/p/a.mdx\n").expect("write log");
        let error = wait_for_dev_tick(&log, 0, "a.mdx", Duration::from_millis(100))
            .await
            .expect_err("an unfinished tick must not satisfy the wait");
        assert!(error.contains("a.mdx"), "{error}");
    }

    #[tokio::test]
    async fn tick_then_idle_ignores_an_idle_marker_from_before_the_write() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = dir.path().join("stderr.log");
        std::fs::write(&log, "[zfb-test] idle\n").expect("write log");
        let from = read_log(&log).len();
        let error = wait_for_dev_tick_then_idle(&log, from, "b.md", Duration::from_millis(100))
            .await
            .expect_err("an idle marker written before the edit must not count");
        assert!(error.contains("b.md"), "{error}");
        let mut text = read_log(&log);
        text.push_str("[zfb-test] tick start:\t/p/b.md\n[zfb-test] tick end\n");
        std::fs::write(&log, &text).expect("append tick");
        wait_for_dev_tick_then_idle(&log, from, "b.md", Duration::from_millis(100))
            .await
            .expect_err("a finished tick without a later idle marker must not count");
        text.push_str("[zfb-test] idle\n");
        std::fs::write(&log, text).expect("append idle");
        wait_for_dev_tick_then_idle(&log, from, "b.md", Duration::from_secs(5))
            .await
            .expect("tick then idle observed");
    }

    #[tokio::test]
    async fn fence_returns_ticks_through_the_sentinel() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = dir.path().join("stderr.log");
        let sentinel = dir.path().join("fence.mdx");
        std::fs::write(&log, "[zfb-test] tick start:\t/old.mdx\n").expect("write log");
        let writer = {
            let log = log.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                let mut text = read_log(&log);
                text.push_str(
                    "[zfb-test] tick end\n\
                     [zfb-test] tick start:\t/p/other.mdx\n[zfb-test] tick end\n\
                     [zfb-test] tick start:\t/p/fence.mdx\n[zfb-test] broadcast: page\n\
                     [zfb-test] tick end\n",
                );
                std::fs::write(&log, text).expect("append log");
            })
        };
        let ticks = fence_dev_ticks(&log, &sentinel, "x", Duration::from_secs(10))
            .await
            .expect("fence tick observed");
        writer.await.expect("writer");
        assert_eq!(ticks.len(), 2, "{ticks:?}");
        assert!(ticks[0].mentions("other.mdx"));
        assert!(ticks[1].mentions("fence.mdx"));
        assert_eq!(read_log(&sentinel), "x");
    }

    #[tokio::test]
    async fn release_barrier_waits_for_the_hold_line_and_times_out() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = dir.path().join("stderr.log");
        let barrier = ReleaseBarrier::new(dir.path(), "ZFB_DEV_TEST_X_RELEASE_FILE", "x phase");
        std::fs::write(&log, "x phase waiting for test release").expect("write log");
        assert!(barrier
            .wait_until_held(&log, Duration::from_millis(100))
            .await
            .is_err());
        std::fs::write(&log, "x phase waiting for test release\n").expect("write log");
        barrier
            .wait_until_held(&log, Duration::from_secs(10))
            .await
            .expect("held");
        let (var, value) = barrier.env();
        assert_eq!(var, "ZFB_DEV_TEST_X_RELEASE_FILE");
        assert!(!Path::new(value).exists());
        barrier.release();
        assert!(Path::new(value).exists());
    }
}
