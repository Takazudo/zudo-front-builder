//! Stops a render that is about to exhaust the V8 heap (#5280).
//!
//! Without this, V8 aborts the whole process with "Fatal JavaScript out of
//! memory" and nothing names the page. V8 calls the near-heap-limit callback
//! on the isolate's own thread, inside the allocation that crossed the limit.
//! The callback asks V8 to stop the running script and raises the limit once,
//! so the script can unwind instead of crashing. The host is not reused
//! afterwards: its heap may still hold the data that filled it.
use std::cell::{Cell, RefCell};
use std::ffi::c_void;

pub(super) struct HeapGuard {
    handle: v8::IsolateHandle,
    exhausted: Cell<bool>,
    limit: Cell<usize>,
    current_request: RefCell<Option<String>>,
    exhausted_request: RefCell<Option<String>>,
}

impl HeapGuard {
    pub(super) fn install(isolate: &mut v8::OwnedIsolate) -> Box<Self> {
        let guard = Box::new(Self {
            handle: isolate.thread_safe_handle(),
            exhausted: Cell::new(false),
            limit: Cell::new(0),
            current_request: RefCell::new(None),
            exhausted_request: RefCell::new(None),
        });
        let data = &*guard as *const Self as *mut c_void;
        isolate.add_near_heap_limit_callback(near_heap_limit, data);
        guard
    }

    pub(super) fn exhausted(&self) -> bool {
        self.exhausted.get()
    }

    /// The URL that the dispatch now running serves, named in the error of
    /// later dispatches if this one exhausts the heap.
    pub(super) fn set_current_request(&self, url: Option<&str>) {
        *self.current_request.borrow_mut() = url.map(str::to_string);
    }

    pub(super) fn error(&self, this_dispatch: bool) -> super::NativeError {
        let limit_mb = self.limit.get() / (1024 * 1024);
        if this_dispatch {
            return super::NativeError::Evaluation(format!(
                "ran out of JavaScript memory (heap limit {limit_mb} MB) and was stopped: the \
                 page or its paths() builds more data than fits, for example in a loop or a \
                 recursion that never ends"
            ));
        }
        let earlier = self
            .exhausted_request
            .borrow()
            .clone()
            .unwrap_or_else(|| "an earlier render".to_string());
        super::NativeError::Evaluation(format!(
            "not rendered: the JavaScript host stopped after {earlier} ran out of memory \
             (heap limit {limit_mb} MB); fix that page first"
        ))
    }
}

unsafe extern "C" fn near_heap_limit(
    data: *mut c_void,
    current_heap_limit: usize,
    _initial_heap_limit: usize,
) -> usize {
    // SAFETY: `data` is the `HeapGuard` box that `NativeHost` owns. The host
    // drops the box only after the isolate, so it outlives every callback.
    let guard = unsafe { &*(data as *const HeapGuard) };
    if guard.exhausted.replace(true) {
        // Still allocating after the first stop: give no more room.
        return current_heap_limit;
    }
    guard.limit.set(current_heap_limit);
    *guard.exhausted_request.borrow_mut() = guard.current_request.borrow().clone();
    guard.handle.terminate_execution();
    // Room for the stopped script to unwind; V8 calls back again if that
    // is not enough, and then aborts.
    current_heap_limit.saturating_add(current_heap_limit / 2)
}
