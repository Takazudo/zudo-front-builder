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

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::task::Waker;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub const BUDGET_ENV: &str = "ZFB_RENDER_TIMEOUT_SECS";
/// The longest renderer request timeout zfb already used (60 s for a
/// production render); a dispatch that settles nothing for this long is
/// stuck, not slow.
pub const DEFAULT_BUDGET_SECS: u64 = 60;

/// The budget for `value` of [`BUDGET_ENV`]: unset, empty or unparsable
/// means the default, `0` means no limit.
pub fn budget_from(value: Option<&str>) -> Option<Duration> {
    let secs = value
        .map(str::trim)
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(DEFAULT_BUDGET_SECS);
    (secs > 0).then(|| Duration::from_secs(secs))
}

pub fn budget_from_env() -> Option<Duration> {
    budget_from(std::env::var(BUDGET_ENV).ok().as_deref())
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
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Fire now: terminate the running script and wake the driver.
    fn fire(&self, state: &mut State) {
        state.deadline = None;
        state.fired = true;
        (self.terminate)();
        if let Some(waker) = state.waker.take() {
            waker.wake();
        }
    }
}

type Registry = Mutex<Vec<Weak<Shared>>>;

/// Live watchdogs, so a shutting-down `zfb dev` can stop every dispatch at
/// once instead of waiting for the budget.
static LIVE: Registry = Mutex::new(Vec::new());

/// Stop every armed dispatch in this process now. Returns how many were
/// stopped.
pub fn stop_all_dispatches() -> usize {
    stop_all_in(&LIVE)
}

fn stop_all_in(registry: &Registry) -> usize {
    let mut live = registry.lock().unwrap_or_else(PoisonError::into_inner);
    live.retain(|weak| weak.strong_count() > 0);
    let mut stopped = 0;
    for shared in live.iter().filter_map(Weak::upgrade) {
        let mut state = shared.lock();
        if state.armed && !state.fired {
            state.by_shutdown = true;
            shared.fire(&mut state);
            stopped += 1;
        }
    }
    stopped
}

pub struct Watchdog {
    budget: Option<Duration>,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Watchdog {
    pub fn new(budget: Option<Duration>, terminate: Terminate) -> Self {
        Self::in_registry(budget, terminate, &LIVE)
    }

    fn in_registry(budget: Option<Duration>, terminate: Terminate, registry: &Registry) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            wake: Condvar::new(),
            terminate,
        });
        registry
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Arc::downgrade(&shared));
        Self {
            budget,
            shared,
            thread: None,
        }
    }

    pub fn budget(&self) -> Option<Duration> {
        self.budget
    }

    /// Start counting for one dispatch.
    pub fn arm(&mut self) {
        {
            let mut state = self.shared.lock();
            state.armed = true;
            state.fired = false;
            state.by_shutdown = false;
        }
        let Some(budget) = self.budget else { return };
        if self.thread.is_none() {
            let shared = self.shared.clone();
            self.thread = std::thread::Builder::new()
                .name("zfb-v8-watchdog".into())
                .spawn(move || run(&shared))
                .ok();
        }
        let mut state = self.shared.lock();
        state.deadline = Some(Instant::now() + budget);
        drop(state);
        self.shared.wake.notify_all();
    }

    /// Progress was made: restart the budget.
    pub fn kick(&self) {
        let Some(budget) = self.budget else { return };
        let mut state = self.shared.lock();
        if state.deadline.is_some() {
            state.deadline = Some(Instant::now() + budget);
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
    fn budget_defaults_to_sixty_seconds_and_zero_turns_it_off() {
        assert_eq!(budget_from(None), Some(Duration::from_secs(60)));
        assert_eq!(budget_from(Some("")), Some(Duration::from_secs(60)));
        assert_eq!(budget_from(Some("abc")), Some(Duration::from_secs(60)));
        assert_eq!(budget_from(Some(" 5 ")), Some(Duration::from_secs(5)));
        assert_eq!(budget_from(Some("0")), None);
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
    fn without_a_budget_no_timer_runs() {
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        let mut dog = Watchdog::new(
            None,
            Box::new(move || {
                seen.fetch_add(1, Ordering::SeqCst);
            }),
        );
        dog.arm();
        assert!(dog.thread.is_none());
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
    fn stop_all_fires_only_armed_watchdogs() {
        // A private registry: the process-wide one would also stop the
        // watchdogs of tests running in parallel.
        static REGISTRY: Registry = Mutex::new(Vec::new());
        let make = || {
            let count = Arc::new(AtomicUsize::new(0));
            let seen = count.clone();
            let dog = Watchdog::in_registry(
                Some(Duration::from_secs(3600)),
                Box::new(move || {
                    seen.fetch_add(1, Ordering::SeqCst);
                }),
                &REGISTRY,
            );
            (dog, count)
        };
        let (mut armed, armed_count) = make();
        let (_idle, idle_count) = make();
        armed.arm();
        assert_eq!(stop_all_in(&REGISTRY), 1);
        assert_eq!(armed_count.load(Ordering::SeqCst), 1);
        assert_eq!(idle_count.load(Ordering::SeqCst), 0);
        assert!(armed.disarm());
        assert_eq!(
            stop_all_in(&REGISTRY),
            0,
            "a fired dispatch is not stopped twice"
        );
    }

    #[test]
    fn stop_all_stops_a_dispatch_without_a_budget() {
        static REGISTRY: Registry = Mutex::new(Vec::new());
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        let mut dog = Watchdog::in_registry(
            None,
            Box::new(move || {
                seen.fetch_add(1, Ordering::SeqCst);
            }),
            &REGISTRY,
        );
        dog.arm();
        assert_eq!(stop_all_in(&REGISTRY), 1);
        assert_eq!(count.load(Ordering::SeqCst), 1);
        assert!(dog.fired());
        assert!(dog.stopped_by_shutdown());
        assert!(dog.disarm());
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
