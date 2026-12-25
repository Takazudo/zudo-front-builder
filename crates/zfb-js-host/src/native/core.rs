//! Thread-owned isolate/context and scoped execution primitives.
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use super::diagnostics::{exception_text, NativeError};
use super::{bootstrap, bridge, diagnostics, heap_guard, modules, platform, services, web};
use crate::dispatch_watchdog as watchdog;

use crate::process::HostThreadGuard;

pub struct NativeHost {
    // Rust drops fields in declaration order. Persistent roots must disappear
    // before OwnedIsolate, including on every early-return/error path.
    pub(super) context: v8::Global<v8::Context>,
    pub(super) modules: Rc<RefCell<modules::ModuleState>>,
    pub(super) services: Option<Rc<RefCell<services::Services>>>,
    pub(super) foreground: std::sync::Arc<platform::ForegroundQueue>,
    foreground_key: usize,
    pub(super) mode_nonce: String,
    pub(super) bundle_installed: bool,
    pub(super) last_install_error: Option<String>,
    pub(super) watchdog: watchdog::Watchdog,
    pub(super) isolate: v8::OwnedIsolate,
    // Dropped after the isolate: V8 holds a raw pointer to it.
    pub(super) heap_guard: Box<heap_guard::HeapGuard>,
    _thread_guard: HostThreadGuard,
}

/// Owned isolate accounting, sampled on the thread that owns the isolate.
#[cfg(feature = "renderer-memory-observe")]
#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct HeapObservation {
    pub used_heap_size: usize,
    pub total_heap_size: usize,
    pub total_physical_size: usize,
    pub external_memory: usize,
    pub malloced_memory: usize,
    pub peak_malloced_memory: usize,
    pub total_allocated_bytes: u64,
    pub total_global_handles_size: usize,
    pub used_global_handles_size: usize,
    pub number_of_native_contexts: usize,
    pub number_of_detached_contexts: usize,
}

impl NativeHost {
    #[cfg(feature = "renderer-memory-observe")]
    pub fn observe_heap(&mut self) -> HeapObservation {
        let stats = self.isolate.get_heap_statistics();
        HeapObservation {
            used_heap_size: stats.used_heap_size(),
            total_heap_size: stats.total_heap_size(),
            total_physical_size: stats.total_physical_size(),
            external_memory: stats.external_memory(),
            malloced_memory: stats.malloced_memory(),
            peak_malloced_memory: stats.peak_malloced_memory(),
            total_allocated_bytes: stats.total_allocated_bytes(),
            total_global_handles_size: stats.total_global_handles_size(),
            used_global_handles_size: stats.used_global_handles_size(),
            number_of_native_contexts: stats.number_of_native_contexts(),
            number_of_detached_contexts: stats.number_of_detached_contexts(),
        }
    }

    pub fn new_config() -> Result<Self, NativeError> {
        Self::new_config_with_polyfills(crate::shims::WEB_POLYFILLS_SRC)
    }

    pub(super) fn new_config_with_polyfills(polyfills: &str) -> Result<Self, NativeError> {
        Self::new_inner(polyfills, None)
    }

    pub(super) fn new_inner(
        polyfills: &str,
        services: Option<services::Services>,
    ) -> Result<Self, NativeError> {
        let thread_guard = HostThreadGuard::acquire().map_err(NativeError::Bootstrap)?;
        bootstrap::initialize().map_err(NativeError::Bootstrap)?;
        let mut isolate = v8::Isolate::new(create_params());
        let heap_guard = heap_guard::HeapGuard::install(&mut isolate);
        let (foreground_key, foreground) = platform::ForegroundQueue::register(&isolate);
        #[cfg(test)]
        super::tests::observe_construction(&foreground);
        // Until `Self` owns the queue (and its Drop closes the entry), an early
        // return must not leave the registry entry behind (review #4258).
        let registered = ForegroundRegistration {
            queue: foreground.clone(),
            key: foreground_key,
            armed: true,
        };
        let services = services.map(|state| Rc::new(RefCell::new(state)));
        if let Some(state) = &services {
            isolate.set_slot(state.clone());
        }
        isolate.set_microtasks_policy(v8::MicrotasksPolicy::Explicit);
        isolate.set_capture_stack_trace_for_uncaught_exceptions(true, 10);
        isolate.add_message_listener(diagnostics::uncaught_message);
        isolate.set_promise_reject_callback(diagnostics::promise_rejected);
        isolate.set_host_import_module_dynamically_callback(modules::dynamic_import);
        isolate.set_host_initialize_import_meta_object_callback(modules::initialize_import_meta);
        let modules = Rc::new(RefCell::new(modules::ModuleState::default()));
        isolate.set_slot(modules.clone());
        isolate.set_slot(web::DecoderSlot::default());
        let context = {
            v8::scope!(let scope, &mut isolate);
            let context = v8::Context::new(scope, Default::default());
            let scope = &mut v8::ContextScope::new(scope, context);
            #[cfg(test)]
            super::tests::prepare_bootstrap(scope);
            bootstrap::install(scope).map_err(NativeError::Bootstrap)?;
            web::install(scope).map_err(NativeError::Bootstrap)?;
            if services.is_some() {
                bridge::install(scope).map_err(NativeError::Bootstrap)?;
            }
            v8::Global::new(scope, context)
        };
        registered.disarm();
        let isolate_handle = isolate.thread_safe_handle();
        let watchdog = watchdog::Watchdog::new(
            watchdog::budget_from_env(),
            Box::new(move || {
                isolate_handle.terminate_execution();
            }),
        );
        let mut host = Self {
            context,
            modules,
            services,
            foreground,
            foreground_key,
            mode_nonce: String::new(),
            bundle_installed: false,
            last_install_error: None,
            watchdog,
            isolate,
            heap_guard,
            _thread_guard: thread_guard,
        };
        host.execute_script("zfb:config_eval_polyfills", polyfills)
            .map_err(|error| {
                NativeError::Evaluation(format!("config-eval polyfill init failed: {error}"))
            })?;
        Ok(host)
    }

    pub(super) fn execute_script(
        &mut self,
        name: &str,
        source: &str,
    ) -> Result<v8::Global<v8::Value>, NativeError> {
        v8::scope!(let scope, &mut self.isolate);
        let context = v8::Local::new(scope, &self.context);
        let scope = &mut v8::ContextScope::new(scope, context);
        v8::tc_scope!(let tc, scope);
        let source = v8::String::new(tc, source)
            .ok_or_else(|| NativeError::Evaluation("V8 source allocation failed".into()))?;
        let origin = script_origin(tc, name, false)?;
        let result =
            v8::Script::compile(tc, source, Some(&origin)).and_then(|script| script.run(tc));
        match result {
            Some(result) => Ok(v8::Global::new(tc, result)),
            None => {
                let exception = tc.exception();
                Err(NativeError::Evaluation(exception_text(tc, exception)))
            }
        }
    }
}

#[cfg(not(test))]
fn create_params() -> v8::CreateParams {
    Default::default()
}

#[cfg(test)]
thread_local! {
    /// A small heap for tests that fill it, so they finish quickly.
    pub(super) static TEST_HEAP_LIMIT: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn create_params() -> v8::CreateParams {
    match TEST_HEAP_LIMIT.with(std::cell::Cell::get) {
        Some(limit) => v8::CreateParams::default().heap_limits(0, limit),
        None => Default::default(),
    }
}

/// Closes the foreground registry entry unless `NativeHost` took ownership.
struct ForegroundRegistration {
    queue: Arc<platform::ForegroundQueue>,
    key: usize,
    armed: bool,
}

impl ForegroundRegistration {
    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for ForegroundRegistration {
    fn drop(&mut self) {
        if self.armed {
            self.queue.close(self.key);
        }
    }
}

impl Drop for NativeHost {
    fn drop(&mut self) {
        // Callbacks cannot outlive a synchronous V8 entry. Clear module roots
        // and remove the callback state's duplicate Rc while the isolate lives.
        self.foreground.close(self.foreground_key);
        self.isolate
            .remove_slot::<Rc<RefCell<services::Services>>>();
        if let Some(services) = &self.services {
            let mut state = services.borrow_mut();
            // Transports drop before persistent resolvers and before the isolate.
            for operation in state.pending.drain(..) {
                drop(operation.transport);
                drop(operation.resolver);
            }
            state.cancellations.clear();
        }
        self.isolate
            .remove_slot::<Rc<RefCell<modules::ModuleState>>>();
        let mut modules = self.modules.borrow_mut();
        modules.main = None;
        modules.worker = None;
        modules.dynamic_self_imports.clear();
        modules.unhandled_rejections.clear();
    }
}

pub(super) fn script_origin<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    name: &str,
    is_module: bool,
) -> Result<v8::ScriptOrigin<'s>, NativeError> {
    let name = v8::String::new(scope, name)
        .ok_or_else(|| NativeError::Evaluation("V8 resource-name allocation failed".into()))?;
    Ok(v8::ScriptOrigin::new(
        scope,
        name.into(),
        0,
        0,
        false,
        -1,
        None,
        false,
        false,
        is_module,
        None,
    ))
}
