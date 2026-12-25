//! Stops a dispatch that makes no progress (R2), and decides when an idle
//! driver may wait (R15).
//!
//! An endless loop in a page, or a `paths()` that never settles, used to
//! block the host forever: `zfb build` hung without naming the route and
//! `zfb dev` stopped answering. A dispatch is armed with a budget; every
//! settled native operation (such as a `fetch`), finished module import or
//! newly started operation restarts it, so slow but progressing work such as
//! many sequential CMS requests is never stopped. Synchronous JavaScript has
//! no such points: a loop that computes for longer than the budget without
//! awaiting anything is stopped.
//! When the budget runs out the watchdog terminates the running JavaScript
//! and wakes the driver, which returns `NativeError::TimedOut`.
//!
//! The budget is `ZFB_RENDER_TIMEOUT_SECS` seconds (default
//! [`DEFAULT_BUDGET_SECS`]); `0` turns the limit off. [`stop_all_dispatches`]
//! stops a running dispatch whatever the budget.
//!
//! `NativeError::TimedOut` is the direct-V8 host's error for it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::task::Waker;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub const BUDGET_ENV: &str = "ZFB_RENDER_TIMEOUT_SECS";
/// The longest renderer request timeout zfb already used (60 s for a
/// production render); a dispatch that settles nothing for this long is
/// stuck, not slow.
pub const DEFAULT_BUDGET_SECS: u64 = 60;

/// The budget for `value` of [`BUDGET_ENV`]: unset or empty means the
/// default, `0` means no limit. Anything else that is not a whole number of
/// seconds is an error naming why; the caller warns and keeps the default.
pub fn budget_from(value: Option<&str>) -> Result<Option<Duration>, String> {
    let secs = match value.map(str::trim) {
        None | Some("") => DEFAULT_BUDGET_SECS,
        Some(raw) => raw
            .parse::<u64>()
            .map_err(|_| "not a whole number of seconds".to_string())?,
    };
    Ok((secs > 0).then(|| Duration::from_secs(secs)))
}

/// [`BUDGET_ENV`], read once per process. An unusable value is ignored with
/// a warning on stderr, as `ZFB_SSR_FETCH_TIMEOUT_MS` is.
pub fn budget_from_env() -> Option<Duration> {
    use std::sync::OnceLock;
    static RESOLVED: OnceLock<Option<Duration>> = OnceLock::new();
    *RESOLVED.get_or_init(|| {
        let raw = std::env::var(BUDGET_ENV).ok();
        budget_from(raw.as_deref()).unwrap_or_else(|reason| {
            eprintln!(
                "[zfb-render] warning: ignoring {BUDGET_ENV}={:?} ({reason}); using the default {DEFAULT_BUDGET_SECS} s",
                raw.unwrap_or_default()
            );
            zfb_types::build_diagnostic_sink::count_printed_warning();
            Some(Duration::from_secs(DEFAULT_BUDGET_SECS))
        })
    })
}

type Terminate = Box<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct State {
    armed: bool,
    deadline: Option<Instant>,
    fired: bool,
    by_shutdown: bool,
    shutdown: bool,
    waker: Option<Waker>,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    terminate: Terminate,
    registry: &'static Registry,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Fire now: terminate the running script and wake the driver.
    fn fire(&self, state: &mut State) {
        state.deadline = None;
        state.fired = true;
        state.by_shutdown |= self.registry.stopped.load(Ordering::SeqCst);
        (self.terminate)();
        if let Some(waker) = state.waker.take() {
            waker.wake();
        }
    }
}

struct Registry {
    live: Mutex<Vec<Weak<Shared>>>,
    /// Set once by [`stop_all_dispatches`]. Dispatches still run, so a
    /// graceful shutdown can finish work such as a boot render, but each
    /// gets at most `grace` without progress: an endless page, or one
    /// queued behind it, cannot hold the shutdown for the full budget, or
    /// for ever when the budget is off.
    stopped: AtomicBool,
    grace: Duration,
}

impl Registry {
    const fn new(grace: Duration) -> Self {
        Self {
            live: Mutex::new(Vec::new()),
            stopped: AtomicBool::new(false),
            grace,
        }
    }
}

/// How long a dispatch may go without progress once shutdown has begun.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(3);

/// Live watchdogs, so a shutting-down `zfb dev` can limit every dispatch to
/// the shutdown grace instead of the budget.
static LIVE: Registry = Registry::new(SHUTDOWN_GRACE);

/// Shutdown has begun: every running dispatch, and every dispatch armed
/// later, is stopped once it goes the short shutdown grace without
/// progress, whatever the budget. Work that progresses, such as a boot
/// render during a graceful drain, still finishes. Returns how many running
/// dispatches were limited.
pub fn stop_all_dispatches() -> usize {
    stop_all_in(&LIVE)
}

fn stop_all_in(registry: &Registry) -> usize {
    registry.stopped.store(true, Ordering::SeqCst);
    let mut live = registry.live.lock().unwrap_or_else(PoisonError::into_inner);
    live.retain(|weak| weak.strong_count() > 0);
    let mut limited = 0;
    let grace_end = Instant::now() + registry.grace;
    for shared in live.iter().filter_map(Weak::upgrade) {
        let mut state = shared.lock();
        if state.armed && !state.fired {
            state.deadline = Some(state.deadline.map_or(grace_end, |at| at.min(grace_end)));
            drop(state);
            shared.wake.notify_all();
            limited += 1;
        }
    }
    limited
}

pub struct Watchdog {
    budget: Option<Duration>,
    registry: &'static Registry,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Watchdog {
    pub fn new(budget: Option<Duration>, terminate: Terminate) -> Self {
        Self::in_registry(budget, terminate, &LIVE)
    }

    fn in_registry(
        budget: Option<Duration>,
        terminate: Terminate,
        registry: &'static Registry,
    ) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            wake: Condvar::new(),
            terminate,
            registry,
        });
        registry
            .live
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Arc::downgrade(&shared));
        Self {
            budget,
            registry,
            shared,
            thread: None,
        }
    }

    pub fn budget(&self) -> Option<Duration> {
        self.budget
    }

    /// Replace the budget; it applies from the next [`arm`](Self::arm).
    pub fn set_budget(&mut self, budget: Option<Duration>) {
        self.budget = budget;
    }

    /// The budget in force now: after [`stop_all_dispatches`], at most the
    /// shutdown grace, even when the budget is off.
    fn effective_budget(&self) -> Option<Duration> {
        if !self.registry.stopped.load(Ordering::SeqCst) {
            return self.budget;
        }
        let grace = self.registry.grace;
        Some(self.budget.map_or(grace, |budget| budget.min(grace)))
    }

    /// Start counting for one dispatch.
    pub fn arm(&mut self) {
        // The thread runs even without a budget: a shutdown can still give
        // this dispatch a deadline.
        if self.thread.is_none() {
            let shared = self.shared.clone();
            self.thread = std::thread::Builder::new()
                .name("zfb-v8-watchdog".into())
                .spawn(move || run(&shared))
                .ok();
        }
        // The budget is read under the lock: `stop_all_in` sets `stopped`
        // before it takes this lock, so either this sees the stop or the
        // stop sees this deadline and shortens it.
        let mut state = self.shared.lock();
        state.armed = true;
        state.fired = false;
        state.by_shutdown = false;
        state.deadline = self
            .effective_budget()
            .map(|budget| Instant::now() + budget);
        drop(state);
        self.shared.wake.notify_all();
    }

    /// Progress was made: restart the budget.
    pub fn kick(&self) {
        let mut state = self.shared.lock();
        if state.deadline.is_some() {
            if let Some(budget) = self.effective_budget() {
                state.deadline = Some(Instant::now() + budget);
            }
        }
    }

    /// The driver to wake when the watchdog fires.
    pub fn register(&self, waker: &Waker) {
        let mut state = self.shared.lock();
        if state.armed {
            state.waker = Some(waker.clone());
        }
    }

    pub fn fired(&self) -> bool {
        self.shared.lock().fired
    }

    /// Whether the last firing came from [`stop_all_dispatches`] rather than
    /// the budget.
    pub fn stopped_by_shutdown(&self) -> bool {
        self.shared.lock().by_shutdown
    }

    /// Stop counting. Returns whether the watchdog fired during this
    /// dispatch; after it has, no further termination can happen.
    pub fn disarm(&self) -> bool {
        let mut state = self.shared.lock();
        state.armed = false;
        state.deadline = None;
        state.waker = None;
        std::mem::take(&mut state.fired)
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.shared.lock().shutdown = true;
        self.shared.wake.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(shared: &Shared) {
    let mut state = shared.lock();
    while !state.shutdown {
        match state.deadline {
            None => {
                state = shared
                    .wake
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            Some(deadline) => {
                let now = Instant::now();
                if now >= deadline {
                    shared.fire(&mut state);
                } else {
                    state = shared
                        .wake
                        .wait_timeout(state, deadline - now)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0;
                }
            }
        }
    }
}

/// R15: V8 reports background work (compilation, GC) without posting a
/// foreground task when it ends, so a driver that waits on it alone was
/// never woken and the build hung. Such a wait re-checks after this delay.
const BACKGROUND_RECHECK: Duration = Duration::from_millis(10);

#[derive(Debug, PartialEq, Eq)]
pub enum IdleWait {
    /// Nothing can settle the promise any more.
    Stuck,
    /// Wait for a wake-up, and also until this time if there is one.
    Until(Option<Instant>),
}

/// What the driver does when the promise is pending and no work is ready.
/// `pending` native operations and foreground task wake-ups wake the driver
/// themselves; background work does not, so it gets a re-check timer
/// (`armed` keeps one that is already running instead of pushing it out).
pub fn idle_wait(
    pending: usize,
    foreground_deadline: Option<Instant>,
    background_work: bool,
    armed: Option<Instant>,
    now: Instant,
) -> IdleWait {
    if foreground_deadline.is_some() {
        return IdleWait::Until(foreground_deadline);
    }
    if background_work {
        let recheck = armed
            .filter(|at| *at > now)
            .unwrap_or(now + BACKGROUND_RECHECK);
        return IdleWait::Until(Some(recheck));
    }
    if pending > 0 {
        return IdleWait::Until(None);
    }
    IdleWait::Stuck
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn counting(budget: Duration) -> (Watchdog, Arc<AtomicUsize>) {
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        let dog = Watchdog::new(
            Some(budget),
            Box::new(move || {
                seen.fetch_add(1, Ordering::SeqCst);
            }),
        );
        (dog, count)
    }

    fn wait_until(mut done: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < end, "condition not reached in 10 s");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn budget_defaults_to_sixty_seconds_zero_turns_it_off_and_junk_is_an_error() {
        assert_eq!(budget_from(None), Ok(Some(Duration::from_secs(60))));
        assert_eq!(budget_from(Some("")), Ok(Some(Duration::from_secs(60))));
        assert_eq!(budget_from(Some(" 5 ")), Ok(Some(Duration::from_secs(5))));
        assert_eq!(budget_from(Some("0")), Ok(None));
        for unusable in ["abc", "-1", "1.5"] {
            assert!(budget_from(Some(unusable)).is_err(), "{unusable}");
        }
    }

    #[test]
    fn fires_once_after_the_budget_without_progress() {
        let (mut dog, count) = counting(Duration::from_millis(50));
        dog.arm();
        wait_until(|| dog.fired());
        assert_eq!(count.load(Ordering::SeqCst), 1);
        assert!(dog.disarm());
        assert!(!dog.fired(), "disarm clears the flag for the next dispatch");
    }

    #[test]
    fn progress_keeps_a_slow_dispatch_alive() {
        let (mut dog, count) = counting(Duration::from_millis(200));
        dog.arm();
        let end = Instant::now() + Duration::from_millis(600);
        while Instant::now() < end {
            dog.kick();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!dog.disarm());
        assert_eq!(count.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_disarmed_watchdog_never_fires() {
        let (mut dog, count) = counting(Duration::from_millis(30));
        dog.arm();
        assert!(!dog.disarm());
        std::thread::sleep(Duration::from_millis(120));
        assert_eq!(count.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn without_a_budget_nothing_fires() {
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        let mut dog = Watchdog::new(
            None,
            Box::new(move || {
                seen.fetch_add(1, Ordering::SeqCst);
            }),
        );
        dog.arm();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(count.load(Ordering::SeqCst), 0);
        assert!(!dog.disarm());
    }

    #[test]
    fn firing_wakes_the_registered_driver() {
        struct Flag(std::sync::atomic::AtomicBool);
        impl std::task::Wake for Flag {
            fn wake(self: Arc<Self>) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let flag = Arc::new(Flag(Default::default()));
        let waker = Waker::from(flag.clone());
        let (mut dog, _) = counting(Duration::from_millis(30));
        dog.arm();
        dog.register(&waker);
        wait_until(|| flag.0.load(Ordering::SeqCst));
        assert!(dog.disarm());
    }

    #[test]
    fn stop_all_limits_running_dispatches_to_the_grace() {
        // A private registry: the process-wide one would also limit the
        // watchdogs of tests running in parallel.
        static REGISTRY: Registry = Registry::new(Duration::from_millis(50));
        let make = |budget| {
            let count = Arc::new(AtomicUsize::new(0));
            let seen = count.clone();
            let dog = Watchdog::in_registry(
                budget,
                Box::new(move || {
                    seen.fetch_add(1, Ordering::SeqCst);
                }),
                &REGISTRY,
            );
            (dog, count)
        };
        let (mut long, long_count) = make(Some(Duration::from_secs(3600)));
        let (mut off, off_count) = make(None);
        let (_idle, idle_count) = make(Some(Duration::from_secs(3600)));
        long.arm();
        off.arm();
        assert_eq!(stop_all_in(&REGISTRY), 2, "only armed dispatches count");
        wait_until(|| long.fired() && off.fired());
        assert!(long.stopped_by_shutdown() && off.stopped_by_shutdown());
        assert_eq!(long_count.load(Ordering::SeqCst), 1);
        assert_eq!(off_count.load(Ordering::SeqCst), 1);
        assert_eq!(idle_count.load(Ordering::SeqCst), 0);
        assert!(long.disarm() && off.disarm());
    }

    #[test]
    fn progress_after_stop_all_keeps_a_dispatch_alive() {
        static REGISTRY: Registry = Registry::new(Duration::from_millis(300));
        let (mut dog, count) = {
            let count = Arc::new(AtomicUsize::new(0));
            let seen = count.clone();
            let dog = Watchdog::in_registry(
                None,
                Box::new(move || {
                    seen.fetch_add(1, Ordering::SeqCst);
                }),
                &REGISTRY,
            );
            (dog, count)
        };
        dog.arm();
        stop_all_in(&REGISTRY);
        for _ in 0..6 {
            std::thread::sleep(Duration::from_millis(30));
            dog.kick();
        }
        assert_eq!(
            count.load(Ordering::SeqCst),
            0,
            "a progressing render finishes"
        );
        assert!(!dog.disarm());
    }

    #[test]
    fn after_stop_all_a_dispatch_gets_only_the_shutdown_grace() {
        static REGISTRY: Registry = Registry::new(Duration::from_millis(50));
        for budget in [Some(Duration::from_secs(3600)), None] {
            let count = Arc::new(AtomicUsize::new(0));
            let seen = count.clone();
            let mut dog = Watchdog::in_registry(
                budget,
                Box::new(move || {
                    seen.fetch_add(1, Ordering::SeqCst);
                }),
                &REGISTRY,
            );
            stop_all_in(&REGISTRY);
            dog.arm();
            assert!(!dog.fired(), "work after the stop may still run");
            wait_until(|| dog.fired());
            assert!(dog.stopped_by_shutdown());
            assert_eq!(count.load(Ordering::SeqCst), 1);
            assert!(dog.disarm());
        }
    }
}

#[cfg(test)]
mod idle_wait_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn nothing_left_is_stuck() {
        assert_eq!(
            idle_wait(0, None, false, None, Instant::now()),
            IdleWait::Stuck
        );
    }

    #[test]
    fn pending_native_work_waits_for_its_own_wake_up() {
        assert_eq!(
            idle_wait(2, None, false, None, Instant::now()),
            IdleWait::Until(None)
        );
    }

    #[test]
    fn a_foreground_timer_sets_the_wake_up() {
        let now = Instant::now();
        let at = now + Duration::from_secs(1);
        assert_eq!(
            idle_wait(0, Some(at), true, None, now),
            IdleWait::Until(Some(at))
        );
    }

    #[test]
    fn background_work_alone_is_rechecked_and_not_pushed_out() {
        let now = Instant::now();
        assert_eq!(
            idle_wait(0, None, true, None, now),
            IdleWait::Until(Some(now + BACKGROUND_RECHECK))
        );
        let armed = now + Duration::from_millis(3);
        assert_eq!(
            idle_wait(0, None, true, Some(armed), now),
            IdleWait::Until(Some(armed))
        );
        let expired = now - Duration::from_millis(1);
        assert_eq!(
            idle_wait(0, None, true, Some(expired), now),
            IdleWait::Until(Some(now + BACKGROUND_RECHECK))
        );
    }
}
