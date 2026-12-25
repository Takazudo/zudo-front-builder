//! Runs one per-page step of the build's HTML post-processing on several
//! threads while keeping the result of a serial loop: outputs come back in
//! page order, the error is the first one in page order, and a panic is
//! raised again on the calling thread with its original payload.
//!
//! Items that share an output path run on one worker in their original
//! order, so two steps never write the same file at once.

use std::collections::HashMap;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

/// Internal knob for comparing one worker with many in tests; not documented
/// for users. Unset, zero or unparsable means "use every available core".
pub const THREADS_ENV: &str = "ZFB_HTML_PASS_THREADS";

/// Worker count for the HTML post-processing passes.
pub fn threads() -> usize {
    threads_from(std::env::var(THREADS_ENV).ok().as_deref())
}

fn threads_from(value: Option<&str>) -> usize {
    value
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(std::num::NonZeroUsize::get)
                .unwrap_or(1)
        })
}

/// What a serial loop over `items` would have produced: the outputs of every
/// item before the first failure, in item order, and that failure.
#[derive(Debug)]
pub struct Ordered<T> {
    pub outputs: Vec<T>,
    pub error: Option<anyhow::Error>,
}

impl<T> Ordered<T> {
    /// The outputs, or the first error when there was one.
    pub fn into_result(self) -> anyhow::Result<Vec<T>> {
        match self.error {
            Some(err) => Err(err),
            None => Ok(self.outputs),
        }
    }
}

enum Slot<T> {
    Pending,
    Done(anyhow::Result<T>),
    Panicked(Box<dyn std::any::Any + Send>),
}

/// Apply `f` to every item on up to `threads` workers.
///
/// Once an item fails, items after it are not started, so every item before
/// the first failure in item order has run, as in a serial loop. Items after
/// it that were already running may have finished; their outputs are
/// dropped. With one worker, or one distinct output path, everything runs on
/// the calling thread.
pub fn run_ordered<I, T, K, F>(items: &[I], threads: usize, target: K, f: F) -> Ordered<T>
where
    I: Sync,
    T: Send,
    K: Fn(&I) -> &Path,
    F: Fn(&I) -> anyhow::Result<T> + Sync,
{
    let groups = group_by_target(items, &target);
    let workers = threads.max(1).min(groups.len());
    if workers <= 1 {
        return run_serial(items, &f);
    }

    let slots: Vec<Mutex<Slot<T>>> = items.iter().map(|_| Mutex::new(Slot::Pending)).collect();
    // Lowest failing item index seen so far; items above it are not started.
    let cutoff = AtomicUsize::new(usize::MAX);
    let next_group = AtomicUsize::new(0);
    // A panic message names the thread, so the workers carry the caller's name
    // and a panic reads the same as it does in a serial run.
    let name = std::thread::current().name().map(str::to_owned);

    std::thread::scope(|scope| {
        for _ in 0..workers {
            let mut builder = std::thread::Builder::new();
            if let Some(name) = &name {
                builder = builder.name(name.clone());
            }
            builder
                .spawn_scoped(scope, || loop {
                    let g = next_group.fetch_add(1, Ordering::Relaxed);
                    let Some(group) = groups.get(g) else { break };
                    for &i in group {
                        if i > cutoff.load(Ordering::Acquire) {
                            break;
                        }
                        let slot = match catch_unwind(AssertUnwindSafe(|| f(&items[i]))) {
                            Ok(result) => Slot::Done(result),
                            Err(payload) => Slot::Panicked(payload),
                        };
                        let failed = !matches!(slot, Slot::Done(Ok(_)));
                        *lock(&slots[i]) = slot;
                        if failed {
                            cutoff.fetch_min(i, Ordering::AcqRel);
                            break;
                        }
                    }
                })
                .expect("failed to spawn an HTML post-processing worker");
        }
    });

    let mut outputs = Vec::with_capacity(items.len());
    for slot in slots {
        match slot.into_inner().unwrap_or_else(|p| p.into_inner()) {
            Slot::Done(Ok(out)) => outputs.push(out),
            Slot::Done(Err(err)) => {
                return Ordered {
                    outputs,
                    error: Some(err),
                }
            }
            Slot::Panicked(payload) => resume_unwind(payload),
            Slot::Pending => unreachable!("an item before the first failure did not run"),
        }
    }
    Ordered {
        outputs,
        error: None,
    }
}

fn run_serial<I, T>(items: &[I], f: &impl Fn(&I) -> anyhow::Result<T>) -> Ordered<T> {
    let mut outputs = Vec::with_capacity(items.len());
    for item in items {
        match f(item) {
            Ok(out) => outputs.push(out),
            Err(err) => {
                return Ordered {
                    outputs,
                    error: Some(err),
                }
            }
        }
    }
    Ordered {
        outputs,
        error: None,
    }
}

/// Item indices grouped by output path, groups in order of first appearance.
fn group_by_target<I>(items: &[I], target: &impl Fn(&I) -> &Path) -> Vec<Vec<usize>> {
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut by_path: HashMap<&Path, usize> = HashMap::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        match by_path.get(target(item)) {
            Some(&g) => groups[g].push(i),
            None => {
                by_path.insert(target(item), groups.len());
                groups.push(vec![i]);
            }
        }
    }
    groups
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;

    fn paths(n: usize) -> Vec<PathBuf> {
        (0..n)
            .map(|i| PathBuf::from(format!("p{i}.html")))
            .collect()
    }

    fn index(p: &Path) -> usize {
        p.to_str().unwrap()[1..]
            .trim_end_matches(".html")
            .parse()
            .unwrap()
    }

    #[test]
    fn threads_env_falls_back_on_zero_or_garbage() {
        let all = threads_from(None);
        assert!(all >= 1);
        assert_eq!(threads_from(Some("0")), all);
        assert_eq!(threads_from(Some("many")), all);
        assert_eq!(threads_from(Some("-2")), all);
        assert_eq!(threads_from(Some(" 3 ")), 3);
    }

    #[test]
    fn outputs_keep_item_order_for_one_and_many_workers() {
        let items = paths(200);
        for threads in [1, 4] {
            let out = run_ordered(&items, threads, PathBuf::as_path, |p| {
                // Uneven work so workers finish out of order.
                if index(p) % 7 == 0 {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                Ok(index(p))
            });
            assert!(out.error.is_none());
            assert_eq!(
                out.outputs,
                (0..200).collect::<Vec<_>>(),
                "threads={threads}"
            );
        }
    }

    #[test]
    fn first_error_in_item_order_wins_and_earlier_items_all_ran() {
        let items = paths(100);
        for threads in [1, 4] {
            let out = run_ordered(&items, threads, PathBuf::as_path, |p| {
                let i = index(p);
                if i == 90 {
                    // Fails first in time, but later in item order.
                    return Err(anyhow::anyhow!("late {i}"));
                }
                if i == 40 {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    return Err(anyhow::anyhow!("early {i}"));
                }
                Ok(i)
            });
            // With several workers 90 may fail before 40 is reached; 40 still
            // runs because it is before the cutoff, and wins as first in order.
            assert_eq!(out.error.expect("an error").to_string(), "early 40");
            assert_eq!(
                out.outputs,
                (0..40).collect::<Vec<_>>(),
                "threads={threads}"
            );
        }
    }

    #[test]
    fn items_after_a_failure_are_not_started_once_it_is_seen() {
        let items = paths(1000);
        let started_late = AtomicBool::new(false);
        let out = run_ordered(&items, 2, PathBuf::as_path, |p| {
            let i = index(p);
            if i == 0 {
                return Err(anyhow::anyhow!("stop"));
            }
            if i > 500 {
                started_late.store(true, Ordering::Relaxed);
            }
            std::thread::sleep(std::time::Duration::from_micros(200));
            Ok(i)
        });
        assert_eq!(out.error.unwrap().to_string(), "stop");
        assert!(out.outputs.is_empty());
        assert!(!started_late.load(Ordering::Relaxed));
    }

    #[test]
    fn a_panic_is_raised_again_with_its_original_payload() {
        let items = paths(50);
        for threads in [1, 4] {
            let caught = std::panic::catch_unwind(|| {
                run_ordered(&items, threads, PathBuf::as_path, |p| {
                    if index(p) == 17 {
                        panic!("page 17 exploded");
                    }
                    Ok(())
                })
            })
            .expect_err("the panic must reach the caller");
            let msg = caught
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| caught.downcast_ref::<&str>().map(|s| (*s).to_owned()))
                .unwrap();
            assert_eq!(msg, "page 17 exploded", "threads={threads}");
        }
    }

    #[test]
    fn workers_carry_the_callers_thread_name() {
        let items = paths(8);
        let names = std::thread::Builder::new()
            .name("caller".into())
            .spawn(move || {
                run_ordered(&items, 4, PathBuf::as_path, |_| {
                    Ok(std::thread::current().name().map(str::to_owned))
                })
                .into_result()
                .unwrap()
            })
            .unwrap()
            .join()
            .unwrap();
        assert!(names.iter().all(|n| n.as_deref() == Some("caller")));
    }

    #[test]
    fn items_sharing_a_target_run_in_order_on_one_worker() {
        // Every other item writes the same path; their order must hold.
        let items: Vec<(PathBuf, usize)> = (0..100)
            .map(|i| {
                let path = if i % 2 == 0 {
                    PathBuf::from("shared.html")
                } else {
                    PathBuf::from(format!("p{i}.html"))
                };
                (path, i)
            })
            .collect();
        let log = Mutex::new(Vec::new());
        let out = run_ordered(
            &items,
            4,
            |(p, _)| p.as_path(),
            |(p, i)| {
                if p.as_os_str() == "shared.html" {
                    lock(&log).push(*i);
                }
                Ok(*i)
            },
        );
        assert_eq!(out.outputs, (0..100).collect::<Vec<_>>());
        assert_eq!(
            log.into_inner().unwrap(),
            (0..100).step_by(2).collect::<Vec<_>>()
        );
    }
}
