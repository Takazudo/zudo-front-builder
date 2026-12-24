//! `zfb build --timing` (#5199): the phase and plugin-hook table printed
//! after a successful build, and the switch for the older
//! `ZFB_BUILD_TIMING` event lines (#2687).

use std::cmp::Reverse;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use zfb_build::PluginHookTiming;

static EVENT_LINES: AtomicBool = AtomicBool::new(false);
static TABLE: Mutex<Option<TimingTable>> = Mutex::new(None);

/// One finished phase: when it started, relative to the start of the
/// table, and how long it took.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PhaseRow {
    pub name: String,
    pub start: Duration,
    pub elapsed: Duration,
}

#[derive(Debug)]
pub(crate) struct TimingTable {
    origin: Instant,
    phases: Vec<PhaseRow>,
    plugin_hooks: Vec<PluginHookTiming>,
}

/// Set up timing for one build: `event_lines` keeps the `ZFB_BUILD_TIMING`
/// stderr events, `table` collects rows for [`take_table`].
pub(crate) fn configure(event_lines: bool, table: bool) {
    EVENT_LINES.store(event_lines, Ordering::Relaxed);
    zfb_build::plugin_runner::set_hook_timings(table);
    *lock() = table.then(|| TimingTable {
        origin: Instant::now(),
        phases: Vec::new(),
        plugin_hooks: Vec::new(),
    });
}

pub(crate) fn event_lines() -> bool {
    EVENT_LINES.load(Ordering::Relaxed)
}

pub(crate) fn table_enabled() -> bool {
    lock().is_some()
}

pub(crate) fn record_phase(name: &str, started: Instant, elapsed: Duration) {
    if let Some(table) = lock().as_mut() {
        table.phases.push(PhaseRow {
            name: name.to_owned(),
            start: started.saturating_duration_since(table.origin),
            elapsed,
        });
    }
}

pub(crate) fn record_plugin_hooks(hooks: Vec<PluginHookTiming>) {
    if let Some(table) = lock().as_mut() {
        table.plugin_hooks = hooks;
    }
}

pub(crate) fn take_table() -> Option<TimingTable> {
    lock().take()
}

fn lock() -> std::sync::MutexGuard<'static, Option<TimingTable>> {
    TABLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl TimingTable {
    /// The table's lines. `total` is the whole build's wall time; time no
    /// top-level phase covers is shown as `other`.
    pub(crate) fn render(&self, total: Duration) -> Vec<String> {
        render(&self.phases, &self.plugin_hooks, total)
    }
}

pub(crate) fn render(
    phases: &[PhaseRow],
    plugin_hooks: &[PluginHookTiming],
    total: Duration,
) -> Vec<String> {
    let mut rows = phases.to_vec();
    // An outer phase that starts at the same instant as an inner one comes
    // first, so the inner one is nested under it.
    rows.sort_by_key(|row| (row.start, Reverse(row.elapsed)));
    let depths: Vec<usize> = rows
        .iter()
        .enumerate()
        .map(|(i, row)| {
            rows.iter()
                .enumerate()
                .filter(|&(j, outer)| j < i && contains(outer, row))
                .count()
        })
        .collect();
    let covered: Duration = rows
        .iter()
        .zip(&depths)
        .filter(|(_, depth)| **depth == 0)
        .map(|(row, _)| row.elapsed)
        .sum();

    let mut phase_cells: Vec<(String, Duration)> = rows
        .iter()
        .zip(&depths)
        .map(|(row, depth)| (format!("{}{}", "  ".repeat(*depth), row.name), row.elapsed))
        .collect();
    phase_cells.push(("other".to_owned(), total.saturating_sub(covered)));
    phase_cells.push(("total".to_owned(), total));

    let width = phase_cells
        .iter()
        .map(|(name, _)| name.chars().count())
        .chain(["phase".len()])
        .max()
        .unwrap_or(0);
    let mut lines = vec![
        "build timing:".to_owned(),
        format!("  {:<width$}  {:>9}  {:>6}", "phase", "time", "share"),
    ];
    for (name, elapsed) in &phase_cells {
        lines.push(format!(
            "  {name:<width$}  {:>9}  {:>6}",
            seconds(*elapsed),
            share(*elapsed, total),
        ));
    }

    if !plugin_hooks.is_empty() {
        let plugin_width = plugin_hooks
            .iter()
            .map(|hook| hook.plugin.chars().count())
            .chain(["plugin".len()])
            .max()
            .unwrap_or(0);
        let hook_width = plugin_hooks
            .iter()
            .map(|hook| hook.hook.chars().count())
            .chain(["hook".len()])
            .max()
            .unwrap_or(0);
        lines.push(String::new());
        lines.push("plugin hooks:".to_owned());
        lines.push(format!(
            "  {:<plugin_width$}  {:<hook_width$}  {:>5}  {:>9}",
            "plugin", "hook", "calls", "time"
        ));
        for hook in plugin_hooks {
            let elapsed = Duration::from_secs_f64(hook.ms.max(0.0) / 1000.0);
            lines.push(format!(
                "  {:<plugin_width$}  {:<hook_width$}  {:>5}  {:>9}",
                hook.plugin,
                hook.hook,
                hook.calls,
                seconds(elapsed)
            ));
        }
    }
    lines
}

fn contains(outer: &PhaseRow, inner: &PhaseRow) -> bool {
    outer.start <= inner.start && inner.start + inner.elapsed <= outer.start + outer.elapsed
}

fn seconds(elapsed: Duration) -> String {
    format!("{:.3}s", elapsed.as_secs_f64())
}

fn share(elapsed: Duration, total: Duration) -> String {
    if total.is_zero() {
        return "-".to_owned();
    }
    format!(
        "{:.1}%",
        elapsed.as_secs_f64() / total.as_secs_f64() * 100.0
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn phase(name: &str, start_ms: u64, elapsed_ms: u64) -> PhaseRow {
        PhaseRow {
            name: name.to_owned(),
            start: Duration::from_millis(start_ms),
            elapsed: Duration::from_millis(elapsed_ms),
        }
    }

    #[test]
    fn nested_phases_are_indented_and_uncovered_time_is_other() {
        let phases = [
            phase("config-load", 0, 100),
            phase("production-assets", 200, 500),
            phase("css", 300, 200),
        ];
        let hooks = [
            PluginHookTiming {
                plugin: "search-index".into(),
                hook: "postBuild".into(),
                calls: 1,
                ms: 250.0,
            },
            PluginHookTiming {
                plugin: "data".into(),
                hook: "virtual module \"virtual:data\"".into(),
                calls: 2,
                ms: 12.5,
            },
        ];
        let lines = render(&phases, &hooks, Duration::from_millis(1000));
        assert_eq!(
            lines,
            [
                "build timing:",
                "  phase                   time   share",
                "  config-load           0.100s   10.0%",
                "  production-assets     0.500s   50.0%",
                "    css                 0.200s   20.0%",
                "  other                 0.400s   40.0%",
                "  total                 1.000s  100.0%",
                "",
                "plugin hooks:",
                "  plugin        hook                           calls       time",
                "  search-index  postBuild                          1     0.250s",
                "  data          virtual module \"virtual:data\"      2     0.013s",
            ]
        );
    }

    #[test]
    fn a_phase_starting_with_its_parent_is_nested_and_counted_once() {
        let phases = [phase("css", 100, 200), phase("production-assets", 100, 500)];
        let lines = render(&phases, &[], Duration::from_millis(1000));
        assert_eq!(
            lines,
            [
                "build timing:",
                "  phase                   time   share",
                "  production-assets     0.500s   50.0%",
                "    css                 0.200s   20.0%",
                "  other                 0.500s   50.0%",
                "  total                 1.000s  100.0%",
            ]
        );
    }

    #[test]
    fn a_build_without_plugins_has_no_plugin_section() {
        let lines = render(&[phase("css", 0, 5)], &[], Duration::from_millis(10));
        assert_eq!(lines.last().unwrap(), "  total     0.010s  100.0%");
        assert!(!lines.iter().any(|line| line.contains("plugin hooks")));
    }
}
