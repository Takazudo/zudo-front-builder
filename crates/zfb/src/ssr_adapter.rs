//! Adapter that fulfils `zfb_server::SsrDispatcher` by routing requests
//! into the long-lived embedded V8 host owned by the dev session
//! (Gap 1 of #367).
//!
//! ## Why the indirection
//!
//! `zfb-server` deliberately doesn't depend on `zfb-render` /
//! `zfb-build`. The dev router asks for a `dyn SsrDispatcher` and
//! the bin crate (here) supplies one that knows how to drive the V8
//! host. The wire shape is intentionally minimal — see
//! `crates/zfb-server/src/ssr.rs` for the full contract.
//!
//! ## Threading model
//!
//! The V8 isolate is pinned to its own OS thread by
//! [`ThreadedV8Host`](crate::v8_host_adapter::ThreadedV8Host) — see
//! that module for the dedicated-thread + mpsc-channel pattern. This
//! adapter doesn't spawn a new thread; it owns a clone of the
//! `Arc<Mutex<Option<RendererState>>>` already in
//! [`DevRenderSession`](crate::commands::dev::DevRenderSession), and
//! goes through it via [`tokio::task::spawn_blocking`] so the axum
//! worker isn't parked on a sync `mpsc::recv()`.
//!
//! ## Concurrency
//!
//! `EmbeddedV8Host::dispatch_fetch` takes `&mut self` — concurrent
//! SSR requests serialise on the renderer mutex. That's an accepted
//! v1 trade-off because the host is single-threaded anyway (one
//! request resolves at a time on the dedicated V8 thread, even if we
//! didn't hold the mutex). Multiple parallel SSR requests would
//! require a host pool, not finer-grained locking.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use zfb_build::renderer::{HttpResponseLike, RendererState};
use zfb_server::{SsrDispatchError, SsrDispatcher, SsrRequest, SsrResponse};

/// Shared, thread-safe handle to the renderer state. Cloned by the
/// dev session's `DevRenderInner` and by this adapter so both layers
/// see the same V8 host without ownership tugs-of-war.
pub type SharedRendererState = Arc<Mutex<Option<RendererState>>>;

/// Adapter that fulfils [`SsrDispatcher`] by dispatching through the
/// renderer's embedded V8 host.
pub struct EmbeddedV8SsrAdapter {
    state: SharedRendererState,
    /// `zfb dev` (cli-4): report a page that failed at request time in the
    /// terminal and, to a browser, as the dev error page.
    project_root: Option<PathBuf>,
}

impl EmbeddedV8SsrAdapter {
    pub fn new(state: SharedRendererState) -> Self {
        Self {
            state,
            project_root: None,
        }
    }

    #[must_use]
    pub fn with_dev_errors(mut self, project_root: PathBuf) -> Self {
        self.project_root = Some(project_root);
        self
    }
}

/// The failure last printed per URL, so one failure is printed once until
/// the page renders again (the #5315 rule). One dev session per process.
static REPORTED_FAILURES: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

/// Whether `message` for `url` is new since the URL last rendered; records it.
fn first_report(url: &str, message: Option<&str>) -> bool {
    let mut guard = REPORTED_FAILURES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let reported = guard.get_or_insert_with(HashMap::new);
    match message {
        None => {
            reported.remove(url);
            false
        }
        Some(message) => {
            reported
                .insert(url.to_string(), message.to_string())
                .as_deref()
                != Some(message)
        }
    }
}

/// A browser navigation asks for HTML; `fetch()` for JSON and tools that
/// send no `Accept` keep the runtime's own body.
fn accepts_html(headers: &std::collections::BTreeMap<String, String>) -> bool {
    headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("accept"))
        .is_some_and(|(_, value)| value.to_ascii_lowercase().contains("text/html"))
}

/// The dev error page answering a failed request-time render.
fn dev_error_response(message: &str) -> SsrResponse {
    SsrResponse {
        status: 500,
        headers: vec![
            ("content-type".into(), "text/html; charset=utf-8".into()),
            ("cache-control".into(), "no-store".into()),
        ],
        body: zfb_server::dev_render_error_page(message).into_bytes(),
    }
}

#[async_trait]
impl SsrDispatcher for EmbeddedV8SsrAdapter {
    async fn dispatch(&self, request: SsrRequest) -> Result<SsrResponse, SsrDispatchError> {
        let state = Arc::clone(&self.state);
        let url_for_err = request.url_path.clone();
        let wants_html = accepts_html(&request.headers);
        let project_root = self.project_root.clone();
        // `dispatch_fetch_full` is sync (it blocks on `mpsc::recv`
        // waiting for the V8 thread's reply); hop to a blocking task
        // so the axum worker thread stays unwedged.
        //
        // The full-fidelity dispatch path (added for issue #367) takes
        // method, headers, and body alongside the URL path so a
        // `prerender = false` page can implement non-GET endpoints
        // exactly the way it would in Cloudflare. The default trait
        // impl on `EmbeddedV8Host` falls back to `dispatch_fetch` for
        // hosts that don't know how to forward the full request shape
        // (test stubs); `ThreadedV8Host` overrides the default and
        // threads everything through.
        let dispatch_result: std::result::Result<
            (HttpResponseLike, Option<zfb_build::renderer::RendererError>),
            zfb_build::renderer::RendererError,
        > = tokio::task::spawn_blocking(move || {
            let mut guard = match state.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            let st = guard.as_mut().ok_or_else(|| {
                zfb_build::renderer::RendererError::EmbeddedV8(
                    "renderer state has been shut down".into(),
                )
            })?;
            let host = st.embedded_v8_host_mut().ok_or_else(|| {
                zfb_build::renderer::RendererError::EmbeddedV8(
                    "renderer is not backed by an embedded V8 host".into(),
                )
            })?;
            // Issue #2014: the ONLY production call site that passes
            // `RequestTime`. This host instance is shared with the dev
            // tick's build-time prerender pass and with the build-time
            // dev content-trace endpoint, so the mode travels with the
            // dispatch rather than living on the host.
            let resp = host.dispatch_fetch_full_with_mode(
                &request.url_path,
                &request.method,
                &request.headers,
                &request.body,
                zfb_build::renderer::DispatchMode::RequestTime,
            )?;
            let failure = project_root.as_deref().and_then(|root| {
                st.runtime_render_failure(
                    &request.url_path,
                    resp.status,
                    &resp.content_type,
                    &resp.body,
                    root,
                )
            });
            Ok((resp, failure))
        })
        .await
        .map_err(|join_err| SsrDispatchError {
            url_path: url_for_err.clone(),
            message: format!("spawn_blocking join error: {join_err}"),
        })?;

        let (resp, failure) = dispatch_result.map_err(|e| SsrDispatchError {
            url_path: url_for_err.clone(),
            message: e.to_string(),
        })?;

        let (Some(failure), Some(root)) = (failure, self.project_root.as_deref()) else {
            if self.project_root.is_some() {
                first_report(&url_for_err, None);
            }
            return Ok(http_response_to_ssr(resp));
        };
        let failure = anyhow::Error::from(failure);
        let message = crate::output::format_error_for_page(&failure, root);
        if first_report(&url_for_err, Some(&message)) {
            crate::output::error(format!(
                "request-time render failed for {url_for_err}\n{}",
                message.trim_end()
            ));
        }
        if wants_html {
            Ok(dev_error_response(message.trim_end()))
        } else {
            Ok(http_response_to_ssr(resp))
        }
    }
}

/// Convert a build-side [`HttpResponseLike`] into a server-side
/// [`SsrResponse`], preserving every header the V8 bundle set.
///
/// Deep-review fix (PR #376): earlier this seam forwarded only
/// `content-type` and silently dropped Cache-Control, Set-Cookie,
/// Location, CORS, and X-* headers — breaking dev/prod parity for
/// `prerender = false` pages. Now ALL headers flow through; the
/// `content_type` field on `HttpResponseLike` is preferred when the
/// header map didn't already carry one (the renderer duplicates
/// content-type out to a typed field for its own hot path).
///
/// Multi-valued headers (notably `Set-Cookie`) are preserved: both sides
/// carry an ordered `Vec<(String, String)>`, so duplicate entries survive
/// the seam verbatim and the zfb-server edge `append`s them onto the
/// `http::HeaderMap`. (Any residual collapse is upstream of this seam, at
/// the JS `Response.headers` → `Record` boundary in `zfb-render`.)
fn http_response_to_ssr(resp: HttpResponseLike) -> SsrResponse {
    let mut headers = resp.headers;
    // The renderer duplicates content-type out to a typed field; fold it
    // back into the header list only when the bundle's own header map did
    // not already carry one (the bundle's Header is the source of truth).
    let has_content_type = headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
    if !resp.content_type.is_empty() && !has_content_type {
        headers.push(("content-type".into(), resp.content_type));
    }
    SsrResponse {
        status: resp.status,
        headers,
        body: resp.body,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_browser_navigation_gets_the_error_page() {
        let mut headers = std::collections::BTreeMap::new();
        assert!(!accepts_html(&headers));
        headers.insert("accept".into(), "application/json".into());
        assert!(!accepts_html(&headers));
        headers.insert(
            "accept".into(),
            "text/html,application/xhtml+xml;q=0.9,*/*;q=0.8".into(),
        );
        assert!(accepts_html(&headers));
    }

    #[test]
    fn the_error_page_escapes_the_message() {
        let page = dev_error_response("Error: <script>alert(1)</script> & \"x\"");
        assert_eq!(page.status, 500);
        let body = String::from_utf8(page.body).unwrap();
        assert!(!body.contains("<script>alert(1)"), "{body}");
        assert!(
            body.contains("&lt;script&gt;alert(1)&lt;/script&gt; &amp;"),
            "{body}"
        );
        assert_eq!(
            first(&page.headers, "content-type").as_deref(),
            Some("text/html; charset=utf-8")
        );
    }

    #[test]
    fn one_failure_is_reported_once_until_the_page_renders_again() {
        let url = "/__ssr-adapter-report-test";
        assert!(first_report(url, Some("boom")));
        assert!(!first_report(url, Some("boom")));
        assert!(first_report(url, Some("other")));
        assert!(!first_report(url, None));
        assert!(first_report(url, Some("other")));
        first_report(url, None);
    }

    /// First value for `name` (case-insensitive) in an ordered header list.
    fn first(headers: &[(String, String)], name: &str) -> Option<String> {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    }

    /// Deep-review regression (PR #376): every header the V8 bundle
    /// sets must reach the SsrResponse — earlier only content-type
    /// survived. Pin Cache-Control + a custom X-Trace-Id to mirror the
    /// classes of header Cloudflare's adapter forwards.
    #[test]
    fn http_response_to_ssr_forwards_all_headers() {
        let headers = vec![
            ("cache-control".into(), "no-store".into()),
            ("x-trace-id".into(), "abc-123".into()),
            ("location".into(), "/elsewhere".into()),
        ];
        let resp = HttpResponseLike {
            status: 302,
            content_type: "text/html; charset=utf-8".into(),
            headers,
            body: b"redirected".to_vec(),
        };
        let ssr = http_response_to_ssr(resp);
        assert_eq!(ssr.status, 302);
        assert_eq!(ssr.body, b"redirected");
        assert_eq!(
            first(&ssr.headers, "cache-control").as_deref(),
            Some("no-store")
        );
        assert_eq!(
            first(&ssr.headers, "x-trace-id").as_deref(),
            Some("abc-123")
        );
        assert_eq!(
            first(&ssr.headers, "location").as_deref(),
            Some("/elsewhere")
        );
        assert_eq!(
            first(&ssr.headers, "content-type").as_deref(),
            Some("text/html; charset=utf-8"),
        );
    }

    /// Multi-valued `Set-Cookie` survives the build→server seam: two
    /// distinct cookies arrive as two entries in the ordered list, not a
    /// single collapsed value (sub #1144).
    #[test]
    fn http_response_to_ssr_preserves_duplicate_set_cookie() {
        let headers = vec![
            ("set-cookie".into(), "a=1; Path=/".into()),
            ("set-cookie".into(), "b=2; Path=/".into()),
        ];
        let resp = HttpResponseLike {
            status: 200,
            content_type: "text/html".into(),
            headers,
            body: Vec::new(),
        };
        let ssr = http_response_to_ssr(resp);
        let cookies: Vec<&str> = ssr
            .headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
            .map(|(_, v)| v.as_str())
            .collect();
        assert_eq!(cookies, vec!["a=1; Path=/", "b=2; Path=/"]);
    }

    /// When the rich `headers` list already carries content-type, it
    /// wins over the duplicated `content_type` field — the JS bundle's
    /// own Header is the source of truth.
    #[test]
    fn http_response_to_ssr_prefers_header_map_content_type() {
        let headers = vec![("content-type".into(), "application/json".into())];
        let resp = HttpResponseLike {
            status: 200,
            content_type: "text/html".into(),
            headers,
            body: b"{}".to_vec(),
        };
        let ssr = http_response_to_ssr(resp);
        assert_eq!(
            first(&ssr.headers, "content-type").as_deref(),
            Some("application/json"),
        );
    }

    /// An empty `content_type` field with no header-list entry yields
    /// no content-type header (defensive parity with the old behaviour).
    #[test]
    fn http_response_to_ssr_omits_content_type_when_empty() {
        let resp = HttpResponseLike {
            status: 204,
            content_type: String::new(),
            headers: Vec::new(),
            body: Vec::new(),
        };
        let ssr = http_response_to_ssr(resp);
        assert!(ssr.headers.is_empty());
    }
}
