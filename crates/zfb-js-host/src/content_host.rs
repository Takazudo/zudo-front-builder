//! Process-wide content service the native bridge's `content` callback
//! forwards to (#4900).
//!
//! `@takazudo/zfb/content`'s `createHostRuntimeProvider` calls
//! `globalThis.__zfbHost.content(op, payloadJson)` and expects a JSON string
//! `{ "ok": true, "value": … }` or `{ "ok": false, "code", "message" }`. The
//! embedding command (`zfb dev`) installs the service that owns the runtime
//! content sources; without one every call reports `unsupported-source`.
use std::sync::{Arc, RwLock};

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
