//! Measurement-only counters for #5269 (`ZFB_DEV_TIMING=1`). Not for merge.
#![allow(missing_docs, clippy::missing_panics_doc)]

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("ZFB_DEV_TIMING").is_ok_and(|raw| {
            let t = raw.trim();
            t.eq_ignore_ascii_case("1") || t.eq_ignore_ascii_case("true")
        })
    })
}

pub struct Counter {
    pub name: &'static str,
    count: AtomicU64,
    ns: AtomicU64,
}

impl Counter {
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            count: AtomicU64::new(0),
            ns: AtomicU64::new(0),
        }
    }
    pub fn add(&self, elapsed: Duration) {
        self.count.fetch_add(1, Ordering::Relaxed);
        self.ns.fetch_add(
            u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
    }
    pub fn bump(&self) {
        self.count.fetch_add(1, Ordering::Relaxed);
    }
    /// Count `n` units with no time (e.g. bytes).
    pub fn add_units(&self, n: u64) {
        self.count.fetch_add(n, Ordering::Relaxed);
    }
    fn read(&self) -> (u64, u64) {
        (
            self.count.load(Ordering::Relaxed),
            self.ns.load(Ordering::Relaxed),
        )
    }
}

pub static MDX_NO_CACHE: Counter = Counter::new("mdx_nocache");
pub static MDX_BYPASS: Counter = Counter::new("mdx_bypass");
pub static MDX_HIT: Counter = Counter::new("mdx_hit");
pub static MDX_MISS: Counter = Counter::new("mdx_miss");
pub static WALK_ENTRY: Counter = Counter::new("walk_entry");
pub static WALK_LIST: Counter = Counter::new("walk_list");
pub static COPY: Counter = Counter::new("copy");
pub static LINK: Counter = Counter::new("link");
pub static WRITE: Counter = Counter::new("write");
pub static GLOB: Counter = Counter::new("glob");
pub static CONTENT_SKIP_HIT: Counter = Counter::new("content_skip_hit");
pub static CONTENT_SKIP_MISS: Counter = Counter::new("content_skip_miss");
pub static SOURCE_SKIP_HIT: Counter = Counter::new("source_skip_hit");
pub static SOURCE_SKIP_MISS: Counter = Counter::new("source_skip_miss");
pub static MIRROR_SKIP_HIT: Counter = Counter::new("mirror_skip_hit");
pub static MIRROR_SKIP_MISS: Counter = Counter::new("mirror_skip_miss");
pub static MATERIALISE_FILE: Counter = Counter::new("materialise_mdx_file");
pub static MATERIALISE_REPEAT: Counter = Counter::new("materialise_mdx_repeat");
pub static MDX_BYTES: Counter = Counter::new("mdx_input_kb");
pub static MDX_PARSE: Counter = Counter::new("mdx_parse");
pub static MDX_REPARSE: Counter = Counter::new("mdx_esm_reparse");
pub static MDX_VISITORS: Counter = Counter::new("mdx_visitors");
pub static MDX_EMIT: Counter = Counter::new("mdx_inner_total");
pub static MDX_POST: Counter = Counter::new("mdx_post");
pub static ISL_SCAN: Counter = Counter::new("islands_scan");
pub static ISL_RESOLVE: Counter = Counter::new("islands_resolve");
pub static ISL_CANON: Counter = Counter::new("islands_canonicalize");
pub static ISL_TSCONFIG_LOCATE: Counter = Counter::new("islands_tsconfig_locate");
pub static ISL_READ: Counter = Counter::new("islands_read");
pub static ISL_PARSE: Counter = Counter::new("islands_parse");
pub static CONTENT_FILES_CANON: Counter = Counter::new("content_files_canonicalize");

static ALL: &[&Counter] = &[
    &MDX_NO_CACHE,
    &MDX_BYPASS,
    &MDX_HIT,
    &MDX_MISS,
    &WALK_ENTRY,
    &WALK_LIST,
    &COPY,
    &LINK,
    &WRITE,
    &GLOB,
    &CONTENT_SKIP_HIT,
    &CONTENT_SKIP_MISS,
    &SOURCE_SKIP_HIT,
    &SOURCE_SKIP_MISS,
    &MIRROR_SKIP_HIT,
    &MIRROR_SKIP_MISS,
    &MATERIALISE_FILE,
    &MATERIALISE_REPEAT,
    &MDX_BYTES,
    &MDX_PARSE,
    &MDX_REPARSE,
    &MDX_VISITORS,
    &MDX_EMIT,
    &MDX_POST,
    &ISL_SCAN,
    &ISL_RESOLVE,
    &ISL_CANON,
    &ISL_TSCONFIG_LOCATE,
    &ISL_READ,
    &ISL_PARSE,
    &CONTENT_FILES_CANON,
];

/// Outcome of the current thread's last MDX compile call.
#[derive(Clone, Copy)]
pub enum MdxOutcome {
    NoCache,
    Bypass,
    Hit,
    Miss,
}

thread_local! {
    static OUTCOME: Cell<MdxOutcome> = const { Cell::new(MdxOutcome::NoCache) };
}

pub fn set_mdx_outcome(outcome: MdxOutcome) {
    OUTCOME.with(|cell| cell.set(outcome));
}

fn threads() -> &'static Mutex<BTreeMap<String, u64>> {
    static T: OnceLock<Mutex<BTreeMap<String, u64>>> = OnceLock::new();
    T.get_or_init(Mutex::default)
}

pub fn thread_label() -> String {
    let current = std::thread::current();
    format!("{}{:?}", current.name().unwrap_or(""), current.id())
}

pub fn record_mdx(elapsed: Duration) {
    let counter = match OUTCOME.with(Cell::get) {
        MdxOutcome::NoCache => &MDX_NO_CACHE,
        MdxOutcome::Bypass => &MDX_BYPASS,
        MdxOutcome::Hit => &MDX_HIT,
        MdxOutcome::Miss => &MDX_MISS,
    };
    counter.add(elapsed);
    let mut map = threads().lock().unwrap_or_else(|p| p.into_inner());
    *map.entry(thread_label()).or_default() += 1;
}

fn named() -> &'static Mutex<BTreeMap<String, (u64, u64)>> {
    static N: OnceLock<Mutex<BTreeMap<String, (u64, u64)>>> = OnceLock::new();
    N.get_or_init(Mutex::default)
}

/// Time under a free-form name (e.g. one markdown visitor type).
pub fn record_named(name: &str, elapsed: Duration) {
    let mut map = named().lock().unwrap_or_else(|p| p.into_inner());
    let slot = map.entry(name.to_string()).or_default();
    slot.0 += 1;
    slot.1 += u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
}

fn counter_deltas(values: &[(u64, u64)]) -> String {
    let mut parts = Vec::new();
    for (counter, (count0, ns0)) in ALL.iter().zip(values) {
        let (count, ns) = counter.read();
        let count = count - count0;
        if count > 0 {
            parts.push(format!(
                "{}={}/{}ms",
                counter.name,
                count,
                (ns - ns0) / 1_000_000
            ));
        }
    }
    parts.join(" ")
}

/// Counter values at one point; [`report`] prints the change since then.
pub struct Mark {
    values: Vec<(u64, u64)>,
    at: Instant,
}

pub fn mark() -> Mark {
    threads().lock().unwrap_or_else(|p| p.into_inner()).clear();
    named().lock().unwrap_or_else(|p| p.into_inner()).clear();
    Mark {
        values: ALL.iter().map(|c| c.read()).collect(),
        at: Instant::now(),
    }
}

pub fn report(label: &str, since: &Mark) {
    if !enabled() {
        return;
    }
    let map = threads().lock().unwrap_or_else(|p| p.into_inner());
    let compile_threads: Vec<String> = map.iter().map(|(k, v)| format!("{k}:{v}")).collect();
    let names = named().lock().unwrap_or_else(|p| p.into_inner());
    let named_parts: Vec<String> = names
        .iter()
        .map(|(k, (c, ns))| format!("{k}={c}/{}ms", ns / 1_000_000))
        .collect();
    std::eprintln!(
        "[zfb-probe] {label} wall={}ms thread={} cpus={} {} mdx_threads=[{}] named=[{}]",
        since.at.elapsed().as_millis(),
        thread_label(),
        std::thread::available_parallelism().map_or(0, usize::from),
        counter_deltas(&since.values),
        compile_threads.join(","),
        named_parts.join(",")
    );
}

/// Successive laps inside one phase; each lap also prints the counters that
/// moved during it.
pub struct Laps {
    phase: &'static str,
    last: Instant,
    values: Vec<(u64, u64)>,
}

impl Laps {
    pub fn new(phase: &'static str) -> Self {
        Self {
            phase,
            last: Instant::now(),
            values: ALL.iter().map(|c| c.read()).collect(),
        }
    }
    pub fn lap(&mut self, name: &str) {
        if !enabled() {
            return;
        }
        let now = Instant::now();
        std::eprintln!(
            "[zfb-probe] lap phase={} step={name} ms={:.1} {}",
            self.phase,
            (now - self.last).as_secs_f64() * 1000.0,
            counter_deltas(&self.values)
        );
        self.last = now;
        self.values = ALL.iter().map(|c| c.read()).collect();
    }
}

/// Time `f` into `counter` when the probe is on.
pub fn timed<T>(counter: &Counter, f: impl FnOnce() -> T) -> T {
    if !enabled() {
        return f();
    }
    let start = Instant::now();
    let out = f();
    counter.add(start.elapsed());
    out
}

/// Adds the time until it is dropped to a counter, when the probe is on.
pub struct Scope(Option<(&'static Counter, Instant)>);

impl Scope {
    pub fn new(counter: &'static Counter) -> Self {
        Self(enabled().then(|| (counter, Instant::now())))
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        if let Some((counter, start)) = self.0 {
            counter.add(start.elapsed());
        }
    }
}
