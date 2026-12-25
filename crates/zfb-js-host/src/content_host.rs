//! Process-wide content service the native bridge's `content` callback
//! forwards to (#4900).
//!
//! `@takazudo/zfb/content`'s `createHostRuntimeProvider` calls
//! `globalThis.__zfbHost.content(op, payloadJson)` and expects a JSON string
//! `{ "ok": true, "value": … }` or `{ "ok": false, "code", "message" }`. The
//! embedding command (`zfb dev`) installs the service that owns the runtime
//! content sources; without one every call reports `unsupported-source`.
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

/// A failed content operation, surfaced to JS as `ContentError(code, message)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentHostError {
    /// One of the `ContentErrorCode` strings.
    pub code: String,
    /// Human-readable diagnostic.
    pub message: String,
}

impl ContentHostError {
    /// Build an error with a code and message.
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
        }
    }
}

/// The host side of runtime content sources.
pub trait ContentHostService: Send + Sync {
    /// Run one operation (`open`, `prepare`, `source`) on a JSON payload.
    ///
    /// # Errors
    /// A [`ContentHostError`] that becomes a `ContentError` in JS.
    fn call(&self, op: &str, payload: &str) -> Result<serde_json::Value, ContentHostError>;
}

static SERVICE: RwLock<Option<Arc<dyn ContentHostService>>> = RwLock::new(None);

/// Install (or replace) the process-wide content service.
pub fn install(service: Arc<dyn ContentHostService>) {
    *SERVICE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(service);
}

/// Remove the process-wide content service.
pub fn clear() {
    *SERVICE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}

/// Dispatch one call and encode the JS-facing JSON envelope.
#[must_use]
pub fn dispatch(op: &str, payload: &str) -> String {
    let service = SERVICE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let result = match service {
        Some(service) => service.call(op, payload),
        None => Err(ContentHostError::new(
            "unsupported-source",
            "this zfb host has no runtime content service",
        )),
    };
    match result {
        Ok(value) => serde_json::json!({ "ok": true, "value": value }).to_string(),
        Err(e) => {
            serde_json::json!({ "ok": false, "code": e.code, "message": e.message }).to_string()
        }
    }
}

/// Content-generation epochs (#5338). A source that replaces its current
/// generation calls [`LeaseTable::supersede`]; a JS call that may read
/// content holds a [`Lease`]. A generation superseded at epoch `e` can still
/// be read by every lease that began at or before `e`, so the source keeps
/// it while [`LeaseTable::may_be_read`] says so. The JS host leases on
/// [`js_calls`]; a source that is not tied to it (a unit test) can use its
/// own table.
pub struct LeaseTable {
    epoch: AtomicU64,
    active: Mutex<BTreeMap<u64, usize>>,
}

impl LeaseTable {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            epoch: AtomicU64::new(0),
            active: Mutex::new(BTreeMap::new()),
        }
    }

    fn active(&self) -> std::sync::MutexGuard<'_, BTreeMap<u64, usize>> {
        self.active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn begin(&self) -> u64 {
        let mut active = self.active();
        let epoch = self.epoch.load(Ordering::SeqCst);
        *active.entry(epoch).or_insert(0) += 1;
        epoch
    }

    fn end(&self, epoch: u64) {
        let mut active = self.active();
        if let Some(count) = active.get_mut(&epoch) {
            *count -= 1;
            if *count == 0 {
                active.remove(&epoch);
            }
        }
    }

    /// Begin a lease at the current epoch.
    pub fn lease(&self) -> Lease<'_> {
        Lease::on(self)
    }

    /// Record that a generation stops being current; returns the epoch it
    /// was superseded at.
    pub fn supersede(&self) -> u64 {
        let _active = self.active();
        self.epoch.fetch_add(1, Ordering::SeqCst)
    }

    /// Whether a generation superseded at `superseded_at` may still be read
    /// by a running lease.
    #[must_use]
    pub fn may_be_read(&self, superseded_at: u64) -> bool {
        self.active()
            .keys()
            .next()
            .is_some_and(|&oldest| oldest <= superseded_at)
    }
}

impl Default for LeaseTable {
    fn default() -> Self {
        Self::new()
    }
}

static LEASES: LeaseTable = LeaseTable::new();

/// The process-wide table the JS host leases on around each call.
#[must_use]
pub fn js_calls() -> &'static LeaseTable {
    &LEASES
}

/// Held while one JS call (a page render, an SSR request, a `paths()`
/// evaluation) runs: every content revision it opened stays readable until
/// it is dropped, also when the call fails, times out or panics.
#[derive(Debug)]
#[must_use = "the lease protects content revisions only while it is held"]
pub struct Lease<'a> {
    table: &'a LeaseTable,
    epoch: u64,
}

/// The process-wide lease the JS host takes around each call.
pub type JsCallLease = Lease<'static>;

impl std::fmt::Debug for LeaseTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LeaseTable").finish_non_exhaustive()
    }
}

impl<'a> Lease<'a> {
    fn on(table: &'a LeaseTable) -> Self {
        Self {
            table,
            epoch: table.begin(),
        }
    }
}

impl JsCallLease {
    /// Begin a lease at the current epoch.
    pub fn begin() -> Self {
        LEASES.lease()
    }
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        self.table.end(self.epoch);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Echo;
    impl ContentHostService for Echo {
        fn call(&self, op: &str, payload: &str) -> Result<serde_json::Value, ContentHostError> {
            if op == "fail" {
                return Err(ContentHostError::new("entry-not-found", "nope"));
            }
            Ok(serde_json::json!({ "op": op, "payload": payload }))
        }
    }

    #[test]
    fn a_lease_protects_only_what_was_superseded_while_it_ran() {
        let table = LeaseTable::new();
        let before = table.supersede();
        let lease = Lease::on(&table);
        assert!(
            !table.may_be_read(before),
            "superseded before the lease began"
        );
        let during = table.supersede();
        assert!(table.may_be_read(during));
        let later = Lease::on(&table);
        drop(lease);
        assert!(
            !table.may_be_read(during),
            "a lease that began after the supersession does not keep it"
        );
        drop(later);
        assert!(table.active().is_empty());
    }

    #[test]
    fn a_lease_is_released_when_its_call_panics() {
        let table = LeaseTable::new();
        let superseded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _lease = Lease::on(&table);
            let superseded = table.supersede();
            assert!(table.may_be_read(superseded));
            panic!("render panicked");
        }));
        assert!(superseded.is_err());
        assert!(
            table.active().is_empty(),
            "the panicking call left its lease"
        );
    }

    #[test]
    fn envelope_round_trip() {
        clear();
        let none: serde_json::Value = serde_json::from_str(&dispatch("open", "{}")).unwrap();
        assert_eq!(none["code"], "unsupported-source");
        install(Arc::new(Echo));
        let ok: serde_json::Value = serde_json::from_str(&dispatch("open", "{\"a\":1}")).unwrap();
        assert_eq!(ok["ok"], true);
        assert_eq!(ok["value"]["op"], "open");
        let err: serde_json::Value = serde_json::from_str(&dispatch("fail", "{}")).unwrap();
        assert_eq!(err["ok"], false);
        assert_eq!(err["code"], "entry-not-found");
        clear();
    }
}
