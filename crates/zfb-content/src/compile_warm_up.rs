//! Compile a collection's uncached Markdown on several threads before the
//! serial walk, so the walk finds every entry in the compile cache.
//!
//! The warm-up only fills [`MdxModuleCache`]. Entries, their order, errors and
//! diagnostics still come from the serial walk alone: a file that fails or
//! panics here is not admitted, so the walk compiles it again and reports it
//! as it would without the warm-up. Worker pipelines are dropped undrained,
//! like the snapshot walk's own pipeline.

use std::fs;
use std::num::NonZeroUsize;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::collection::EntryKind;
use crate::frontmatter;
use crate::mdx_jsx_emit::{compile_mdx_to_jsx_module_cached_with_deps, MdxModuleCache};
use crate::pipeline::Pipeline;
use crate::pipeline_spec::PipelineSpec;

/// More workers than this gained nothing measurable and only add memory.
const MAX_WORKERS: usize = 8;
/// Each worker needs this many uncached files, so a small change (one edit
/// in `zfb dev`) starts no thread and takes the serial path unchanged.
const FILES_PER_WORKER: usize = 16;
/// The Linux main-thread default; a page that compiles on the main thread
/// must not overflow a worker (Rust's 2 MiB default), as an overflow aborts.
const WORKER_STACK_BYTES: usize = 8 * 1024 * 1024;

/// How the serial walk may warm the cache first: the spec its pipeline was
/// built from, so each worker builds an identical one, and the most workers.
#[derive(Clone, Copy)]
pub(crate) struct WarmUp<'a> {
    pub(crate) spec: &'a PipelineSpec,
    pub(crate) max_workers: usize,
}

impl<'a> WarmUp<'a> {
    pub(crate) fn new(spec: &'a PipelineSpec) -> Self {
        Self {
            spec,
            max_workers: default_max_workers(),
        }
    }
}

fn default_max_workers() -> usize {
    std::thread::available_parallelism()
        .map_or(1, NonZeroUsize::get)
        .min(MAX_WORKERS)
}

/// Workers for `uncached` files: none below two, so a warm-up is never just
/// the serial compile moved to another thread.
pub(crate) fn worker_count(uncached: usize, max_workers: usize) -> usize {
    let workers = max_workers.min(uncached / FILES_PER_WORKER);
    if workers < 2 {
        0
    } else {
        workers
    }
}

struct Job {
    path: PathBuf,
    body: String,
}

/// Compile the Markdown files of `files` that `cache` does not hold yet, on
/// [`worker_count`] threads. `pipeline` is the walk's own pipeline, used here
/// only to key the cache lookups; the walk resets its per-file state again
/// before each entry. Returns the number of workers that ran (0: none).
pub(crate) fn warm_collection(
    files: &[PathBuf],
    cache: &MdxModuleCache,
    pipeline: &mut Pipeline,
    warm: WarmUp<'_>,
) -> usize {
    if worker_count(files.len(), warm.max_workers) == 0 {
        return 0;
    }
    let Some(fingerprint) = pipeline.config_fingerprint() else {
        return 0;
    };
    let jobs: Vec<Job> = files
        .iter()
        .filter_map(|path| uncached_job(path, cache, &fingerprint, pipeline))
        .collect();
    let workers = worker_count(jobs.len(), warm.max_workers);
    // A clear-on-overflow cache would drop what was warmed; a retaining one
    // declines the rest, which the walk then compiles a second time.
    if workers == 0 || jobs.len() > cache.room_for_new_entries() {
        return 0;
    }
    run_workers(
        &jobs,
        workers,
        || warm.spec.build_pipeline().ok(),
        |pipeline, job| {
            pipeline.reset_per_entry();
            pipeline.set_resolve_links_source_file(job.path.clone());
            let _ = compile_mdx_to_jsx_module_cached_with_deps(
                &job.body,
                &job.path,
                Some(cache),
                Some(pipeline),
            );
        },
        || cache.room_for_new_entries() > 0,
    );
    #[cfg(test)]
    cache.warm_workers.fetch_add(workers, Ordering::Relaxed);
    workers
}

/// The body the walk would compile for `path`, when the cache lacks it.
/// Anything that fails to read is left to the walk, which reports it.
fn uncached_job(
    path: &Path,
    cache: &MdxModuleCache,
    fingerprint: &str,
    pipeline: &mut Pipeline,
) -> Option<Job> {
    if crate::collection::entry_kind_from_path(path) != EntryKind::Markdown {
        return None;
    }
    let raw = fs::read_to_string(path).ok()?;
    let body = frontmatter::extract(path, &raw)
        .ok()?
        .body
        .unwrap_or_default();
    pipeline.reset_per_entry();
    pipeline.set_resolve_links_source_file(path.to_path_buf());
    if cache.holds(&body, path, fingerprint, pipeline) {
        return None;
    }
    Some(Job {
        path: path.to_path_buf(),
        body,
    })
}

/// Run `compile` over `jobs` on `workers` threads (this one included), each
/// with its own pipeline from `make_pipeline`, while `keep_going` holds.
/// A job that panics stops its worker (its pipeline's state is unknown);
/// the others carry on. Returns how many jobs finished without a panic.
fn run_workers<J: Sync>(
    jobs: &[J],
    workers: usize,
    make_pipeline: impl Fn() -> Option<Pipeline> + Sync,
    compile: impl Fn(&mut Pipeline, &J) + Sync,
    keep_going: impl Fn() -> bool + Sync,
) -> usize {
    let next = AtomicUsize::new(0);
    let finished = AtomicUsize::new(0);
    let work = || {
        let Some(mut pipeline) = make_pipeline() else {
            return;
        };
        while keep_going() {
            let Some(job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) else {
                return;
            };
            if catch_unwind(AssertUnwindSafe(|| compile(&mut pipeline, job))).is_err() {
                return;
            }
            finished.fetch_add(1, Ordering::Relaxed);
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..workers {
            // A thread that cannot start leaves its share to the others.
            let _ = std::thread::Builder::new()
                .name("zfb-content-compile".into())
                .stack_size(WORKER_STACK_BYTES)
                .spawn_scoped(scope, work);
        }
        work();
    });
    finished.into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn a_single_edit_starts_no_worker_5361() {
        for uncached in 0..32 {
            assert_eq!(worker_count(uncached, 8), 0, "{uncached} uncached");
        }
        assert_eq!(worker_count(32, 8), 2);
        assert_eq!(worker_count(1_000, 4), 4);
        assert_eq!(worker_count(1_000, 1), 0);
    }

    #[test]
    fn a_panicking_job_stops_only_its_worker_and_skips_nothing_else_5361() {
        let jobs: Vec<usize> = (0..200).collect();
        let done = Mutex::new(Vec::new());
        let finished = run_workers(
            &jobs,
            4,
            || Some(Pipeline::new()),
            |_, job| {
                assert!(*job != 57, "injected panic");
                done.lock().unwrap().push(*job);
            },
            || true,
        );
        let mut done = done.into_inner().unwrap();
        done.sort_unstable();
        assert_eq!(finished, done.len());
        assert!(!done.contains(&57));
        // Every other job ran: the three remaining workers took them all.
        assert_eq!(done.len(), 199);
    }

    #[test]
    fn workers_stop_once_told_to_5361() {
        let jobs: Vec<usize> = (0..100).collect();
        let started = AtomicUsize::new(0);
        let finished = run_workers(
            &jobs,
            4,
            || Some(Pipeline::new()),
            |_, _| {
                started.fetch_add(1, Ordering::Relaxed);
            },
            || started.load(Ordering::Relaxed) < 10,
        );
        assert!(finished < 100, "{finished}");
    }
}
