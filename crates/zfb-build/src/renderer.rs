//! Build-time render **orchestrator** — wave 2 / T6.
//!
//! Ties together the wave-1 outputs of the SSG-render epic:
//!
//! - The bundler ([`crate::bundler`]) emits a single self-contained
//!   Worker bundle (`bundle.mjs` + `bundle.mjs.map`) plus a
//!   [`BundleManifest`] enumerating the routes the worker can serve.
//! - The router (`zfb-router`) and the static `paths()` expansion of
//!   each page module produce the **route universe**: every concrete
//!   URL the build wants on disk.
//! - The TSX frontmatter extractor ([`zfb_content::tsx_frontmatter`])
//!   produces the **prerender map**: page-route → `bool` flagging
//!   whether the page is SSG (default `true`) or SSR-only (`false`).
//!
//! Given those inputs, [`render_all`] does five things:
//!
//! 1. Partitions the route universe into SSG vs SSR using the
//!    prerender map. SSR-only routes are collected into [`SsrManifest`]
//!    and **not** rendered now — they are handed back to the caller
//!    (T7) for use at runtime.
//! 2. Constructs the embedded V8 host (in-process) from the bundle
//!    path. The host is long-lived across the entire build so V8's
//!    module parse cost is paid once.
//! 3. For each SSG route, dispatches the request directly to the
//!    in-process host without a TCP hop. Non-2xx responses are
//!    surfaced as [`RendererError::RenderFailed`] with a re-projected
//!    source location (see step 5).
//! 4. For HTTP backends ([`Backend::Existing`]): `GET`s the worker via
//!    `reqwest::blocking` against the supplied base URL instead.
//! 5. On any worker-thrown error containing a JS stack pointing at the
//!    bundle, the [`sourcemap`] crate walks the bundle's `.map` and
//!    re-projects each frame to the user's `.tsx` / `.mdx` source
//!    location. The error message names the user file so the operator
//!    can fix the page directly without grepping minified bundle output.
//!
//! ### Dev mode (T7 will consume this)
//!
//! `zfb dev` cannot afford to start a fresh host per file save.
//! [`start`] returns a [`RendererState`] that owns the long-lived
//! embedded V8 host; [`render_one`] drives a single route against it;
//! and [`shutdown`] tears the host down on dev-server exit. The same
//! host and source-map are reused across renders — when the bundle
//! changes on disk, T7 swaps the [`RendererState`] for a new one via
//! [`reload`] rather than mutating the old one in-place.
//!
//! ### What this module is NOT responsible for
//!
//! - **Wrapping the bundler output into a Worker entry.** The renderer
//!   takes a `bundle_path` that already exports `default { fetch }`.
//!   The bundler emits that wrapper today (synthetic `entry.mjs` —
//!   see `zfb_build::bundler::write_entry_module`) by importing the
//!   page modules' `routes` and constructing a
//!   `createPageRouter` instance. Keeping the wrapping decision
//!   (framework choice, `ContentSnapshot` shape, render-to-string
//!   adapter) in the bundler layer means the renderer stays neutral
//!   about which JSX runtime is in play.
//! - **Determining the route universe.** The caller already has the
//!   router scan + `paths()` expansion. The renderer is given the
//!   list and trusts it.
//! - **Reading the prerender flag from disk.** The caller passes the
//!   pre-extracted map.
//!
//! ### Test surface
//!
//! The bulk of the test suite uses [`Backend::Stub`] to answer requests
//! from a closure — no HTTP client, no subprocess, no V8. This eliminates
//! the TCP round-trip overhead from unit tests. See the test module at the
//! bottom of the file.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::bundler::BundleManifest;
use zfb_types::{normalize_path_lexical, path_to_posix_string};

/// Re-exported so consumers of [`EmbeddedV8Host`] can name the
/// per-dispatch mode without depending on `zfb-render` directly.
/// Deliberately from `zfb_render`'s ungated `dispatch_mode` module — the
/// trait below is compiled with and without the `direct-v8` feature.
pub use zfb_render::DispatchMode;

// ---------------------------------------------------------------------------
// Public types — input
// ---------------------------------------------------------------------------

/// One concrete URL the build wants on disk.
///
/// The renderer treats `url_path` as opaque: it sends a `GET` for it
/// and writes the response body to `output_path` under `dist_dir`.
/// `route_key` is the page module's route template (e.g. `/blog/[slug]`)
/// — it's the join key between the route universe and the prerender
/// map. The caller produces these by combining `zfb-router`'s scan
/// with each page's `paths()` static expansion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteUniverseEntry {
    /// Concrete URL path the worker is asked to serve. Examples:
    /// `/`, `/about`, `/blog/hello-world`, `/feed.xml`.
    pub url_path: String,
    /// Filesystem-relative output path under `dist_dir`. Examples:
    /// `index.html`, `about/index.html`, `blog/hello-world/index.html`,
    /// `feed.xml`. The renderer writes exactly here — it does not
    /// invent extensions or rewrite trailing slashes.
    pub output_path: PathBuf,
    /// Page-route template (Hono `:param` style or whatever the
    /// router uses internally — kept opaque). Used as the lookup key
    /// against `prerender_map`.
    pub route_key: String,
    /// When `true`, this route was produced from a `.html` source file.
    /// The renderer bypasses V8 dispatch and copies the source body
    /// verbatim to `output_path`. `source_path` must be `Some` in this
    /// case — it is joined with `project_root` to read the source file.
    pub static_html: bool,
    /// Path to the source file. Required when `static_html` is `true`
    /// so the renderer can read the body. `None` for normal JS-rendered
    /// routes. May be absolute (current `render_pipeline.rs` plumbing
    /// passes the absolute path from `WalkDir`) or project-relative;
    /// the renderer's read joins it with `project_root`, which is a
    /// no-op for absolute paths.
    pub source_path: Option<PathBuf>,
}

/// The HTTP-like response returned by [`EmbeddedV8Host::dispatch_fetch`]
/// and by the [`Backend::Stub`] handler closure.
///
/// Carries the minimal surface the renderer needs: body bytes, HTTP
/// status code, content-type header, and any additional response
/// headers the V8 bundle wants to set. `content_type` is duplicated
/// from `headers["content-type"]` because the renderer's HEAD-injection
/// path reads it on the hot path.
///
/// Response headers travel as an ordered `Vec<(String, String)>`
/// multimap so multi-valued headers (most notably `Set-Cookie`, which
/// Cloudflare allows multiple of in a single response) survive: each
/// entry is kept verbatim rather than collapsing to a last-value-wins
/// map. The zfb-server edge converts this list to `http::HeaderMap` with
/// `append` (not `insert`) so the duplicates reach the wire. (A residual
/// collapse remains upstream of this struct at the JS `Response.headers`
/// → `Record<string,string>` boundary in `zfb-render`/`plugin_runner`,
/// where the dispatch glue serialises headers as a JS object; lifting
/// that needs a `getSetCookie()`-aware bundle template and is out of
/// scope here.)
#[derive(Debug, Clone, Default)]
pub struct HttpResponseLike {
    /// HTTP status code (e.g. 200, 404, 500).
    pub status: u16,
    /// Value of the `Content-Type` response header, or an empty string
    /// when absent.
    pub content_type: String,
    /// All other response headers from the V8 bundle's `Response`, as an
    /// ordered list of `(name, value)` pairs. Keys are lowercase to
    /// mirror the canonicalisation `EmbeddedV8RenderHost::dispatch_fetch`
    /// performs on the way out. Duplicate names are preserved in order
    /// (e.g. two `set-cookie` entries). `content-type` may or may not
    /// appear here — callers should prefer the dedicated
    /// [`Self::content_type`] field on the hot path and merge `headers`
    /// afterwards.
    pub headers: Vec<(String, String)>,
    /// Full response body bytes.
    pub body: Vec<u8>,
}

/// Trait object boundary for the in-process V8 render host.
///
/// `EmbeddedV8RenderHost` is the sole production impl. The
/// trait is intentionally thin — only `dispatch_fetch` is needed by
/// this crate; the full `RenderHost` trait lives in `zfb-render` for
/// the higher-level render orchestration.
///
/// The trait requires `Send` (but not `Sync`): a V8 isolate must not be
/// called from multiple threads simultaneously (`!Sync`), but ownership
/// can be transferred between threads. In dev mode the host is wrapped
/// in `Mutex<Option<RendererState>>` — the lock provides the single-
/// thread access guarantee; `Send` is needed for the `Mutex` guard
/// to cross the `PageRenderer` closure's `Send` bound.
pub trait EmbeddedV8Host: Send {
    /// Dispatch a synthetic HTTP GET for `url_path` against the loaded
    /// bundle and return the response.
    ///
    /// `url_path` is the URL path component only (e.g. `/about`,
    /// `/blog/hello-world`). The host constructs a full request URL by
    /// prepending a synthetic origin (e.g. `http://localhost`).
    ///
    /// Errors are surfaced as `RendererError::EmbeddedV8` — the caller
    /// does NOT see HTTP errors here; a non-2xx from the bundle handler
    /// is still returned as `Ok(HttpResponseLike { status: 500, … })`.
    /// Only infrastructure-level failures (isolate crash, OOM, etc.)
    /// return `Err`.
    fn dispatch_fetch(&mut self, url_path: &str) -> Result<HttpResponseLike, RendererError>;

    /// Dispatch a synthetic HTTP request with full method / headers /
    /// body against the loaded bundle (issue #367 / Gap 1).
    ///
    /// `url_path` is the same path-and-query shape `dispatch_fetch`
    /// takes (e.g. `/api/submit?since=42`). `headers` keys are
    /// case-insensitive on the wire; the host normalises them. `body`
    /// is the raw bytes the client sent — empty for GET/HEAD, the
    /// POST/PUT payload for write methods.
    ///
    /// **This method is build-time by definition** — it forwards to
    /// [`Self::dispatch_fetch_full_with_mode`] with
    /// [`DispatchMode::BuildTime`] and is deliberately NOT overridable
    /// as a mode-bearing seam (issue #2014). Request-time SSR must call
    /// [`Self::dispatch_fetch_full_with_mode`] explicitly; see that
    /// method's docs for why `dispatch_fetch_full` cannot serve as the
    /// seam on its own.
    fn dispatch_fetch_full(
        &mut self,
        url_path: &str,
        method: &str,
        headers: &std::collections::BTreeMap<String, String>,
        body: &[u8],
    ) -> Result<HttpResponseLike, RendererError> {
        self.dispatch_fetch_full_with_mode(url_path, method, headers, body, DispatchMode::BuildTime)
    }

    /// [`Self::dispatch_fetch_full`] plus the per-dispatch
    /// [`DispatchMode`] (issue #2014, epic #2012).
    ///
    /// This — not `dispatch_fetch_full` — is the mode-bearing entry
    /// point, and it is the method production implementers override.
    ///
    /// Why `dispatch_fetch_full` is not a usable seam on its own:
    /// `crates/zfb/src/commands/dev.rs` calls it for the **build-time**
    /// dev content-trace endpoint against the very same host instance
    /// that `crates/zfb/src/ssr_adapter.rs` uses for request-time SSR.
    /// Hard-coding `RequestTime` inside the `ThreadedV8Host` override
    /// would hand build-time capability to that caller; leaving the
    /// build-time default would deny legitimate SSR. Mode is therefore
    /// a caller-supplied argument, and it is never inferred from the
    /// endpoint, the URL, or the presence of a body.
    ///
    /// Exactly one production call site passes
    /// [`DispatchMode::RequestTime`]: `crates/zfb/src/ssr_adapter.rs`.
    ///
    /// Default implementation forwards to [`Self::dispatch_fetch`] for
    /// backwards compatibility — `Backend::Stub` and test doubles keep
    /// working unchanged, and a host that cannot carry the full request
    /// shape cannot carry a mode either.
    fn dispatch_fetch_full_with_mode(
        &mut self,
        url_path: &str,
        method: &str,
        headers: &std::collections::BTreeMap<String, String>,
        body: &[u8],
        mode: DispatchMode,
    ) -> Result<HttpResponseLike, RendererError> {
        // Silence unused warnings on the default path — the override
        // in `ThreadedV8Host` is the load-bearing implementation.
        let _ = (method, headers, body, mode);
        self.dispatch_fetch(url_path)
    }

    /// Drain worker console output buffered since the last drain
    /// (issue #700).
    ///
    /// Returns the captured lines (each prefixed with its console
    /// level, e.g. `[log] …`) joined with `\n`, and clears the
    /// host-side buffer. The renderer calls this AFTER a render pass
    /// completes or fails — never mid-dispatch — so implementations
    /// may assume no render request is in flight.
    ///
    /// `&mut self` because a real drain mutates host state (clears
    /// the buffer); the production `ThreadedV8Host` round-trips to
    /// its pinned isolate thread. The default returns an empty
    /// string so stub hosts and test doubles stay source-compatible.
    fn drain_console_logs(&mut self) -> String {
        String::new()
    }
}

/// Factory type for constructing an [`EmbeddedV8Host`] from a bundle path.
///
/// Wrapping in `Arc` lets [`Backend`] remain `Clone` while still
/// carrying an `Fn` closure with non-Clone captures. The factory is
/// called once per `launch()` / `start()` invocation (i.e. once per
/// build or once per dev-mode `reload()`). The returned host is
/// `Box<dyn EmbeddedV8Host>` so the factory itself does not need to
/// know the concrete type at the call site.
///
/// The factory receives the resolved `bundle_path` (absolute) so
/// callers can pass compat-flags, module-resolver overrides, or other
/// construction-time concerns without plumbing them through the renderer.
pub type EmbeddedV8HostFactory =
    Arc<dyn Fn(&Path) -> Result<Box<dyn EmbeddedV8Host>, RendererError> + Send + Sync>;

/// The renderer's backend selector.
///
/// `Existing` stays for side-by-side testing against a pre-running HTTP
/// server. `EmbeddedV8` is the production path (in-process V8 isolate).
/// `Stub` is the unit-test surface.
///
/// Default (via manual impl) is `EmbeddedV8` with a no-op factory stub
/// that returns an error — callers must supply a real factory before
/// invoking [`render_all`] or [`start`].
#[derive(Clone)]
pub enum Backend {
    /// Skip host construction and use this base URL (e.g.
    /// `http://127.0.0.1:54321/`). The renderer still does the GET
    /// loop, dist write, and source-map error re-projection. Useful for
    /// testing against a pre-running HTTP server without spawning a new host.
    Existing { base_url: String },
    /// In-process V8 isolate (via `EmbeddedV8RenderHost`).
    ///
    /// `host_factory` is called once per build/reload to construct the
    /// host from the bundle path. The factory typically instantiates
    /// `EmbeddedV8RenderHost::new(bundle_path)`. Wrapping in `Arc`
    /// keeps `Backend` cheaply clone-able even though the factory is
    /// a closure.
    ///
    /// Compiled in only when the `direct-v8` cargo feature is on
    /// (issue #371, sub-task 4.1a). On the V8-off path the variant
    /// is absent and callers that want SSR/SSG dispatch must use the
    /// `Existing` or `Stub` backends instead.
    #[cfg(feature = "direct-v8")]
    EmbeddedV8 { host_factory: EmbeddedV8HostFactory },
    /// In-process stub handler for unit tests.
    ///
    /// The closure receives the URL path (e.g. `/about`) and returns an
    /// [`HttpResponseLike`]. No HTTP client is created; no subprocess is
    /// spawned. This replaces the old `Backend::Existing`-against-a-fake-
    /// HTTP-server pattern so renderer logic is testable without a real
    /// TCP server.
    ///
    /// The closure is wrapped in `Arc` so `Backend` remains `Clone`.
    Stub {
        handler: Arc<dyn Fn(&str) -> HttpResponseLike + Send + Sync>,
    },
}

impl std::fmt::Debug for Backend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Backend::Existing { base_url } => {
                write!(f, "Backend::Existing {{ base_url: {base_url:?} }}")
            }
            #[cfg(feature = "direct-v8")]
            Backend::EmbeddedV8 { .. } => write!(f, "Backend::EmbeddedV8 {{ .. }}"),
            Backend::Stub { .. } => write!(f, "Backend::Stub {{ .. }}"),
        }
    }
}

impl Default for Backend {
    /// Default is `Existing { base_url: String::new() }`. Callers that
    /// actually dispatch requests should replace this with a meaningful
    /// backend before calling [`render_all`] or [`start`]. The default
    /// is provided so builders / test harnesses can use `..Default::default()`
    /// in struct literals without specifying every field.
    fn default() -> Self {
        Backend::Existing {
            base_url: String::new(),
        }
    }
}

/// A live backend ready to dispatch render requests.
///
/// Returned by [`launch`] and owned by both the one-shot [`render_all`]
/// path and the long-lived [`RendererState`] path.
///
/// Variants map to the corresponding [`Backend`] variants:
/// - `Http` — existing HTTP server. Requests go through
///   `reqwest::blocking::Client` against `base_url`.
/// - `EmbeddedV8` — in-process V8 host. Requests are dispatched
///   directly without a TCP hop. The `guard` owns the `Box<dyn
///   EmbeddedV8Host>` so the drop contract (isolate destroy on panic)
///   is enforced even if `terminate()` is never called explicitly.
/// - `Stub` — unit-test closure. Requests are answered in-process by
///   the handler without any I/O.
enum BackendHandle {
    /// HTTP path: `Backend::Existing` (pre-running server).
    Http {
        base_url: String,
        client: reqwest::blocking::Client,
    },
    /// In-process V8 isolate (`EmbeddedV8RenderHost`).
    ///
    /// `guard` owns the host (`guard.host: Option<Box<dyn EmbeddedV8Host>>`).
    /// Dispatch calls `guard.host.as_mut().unwrap().dispatch_fetch(…)`.
    /// `terminate()` calls `guard.terminate()` which drops the host (and
    /// thus the V8 isolate) synchronously.
    ///
    /// Gated behind `direct-v8` (issue #371, sub-task 4.1a).
    #[cfg(feature = "direct-v8")]
    EmbeddedV8 { guard: EmbeddedV8Guard },
    /// Unit-test stub: answers requests with a closure.
    Stub {
        handler: Arc<dyn Fn(&str) -> HttpResponseLike + Send + Sync>,
    },
}

impl BackendHandle {
    fn dispatch(&mut self, url_path: &str) -> Result<HttpResponseLike, RendererError> {
        match self {
            BackendHandle::Http { base_url, client } => {
                let url = join_url(base_url, url_path);
                let resp = client.get(&url).send().map_err(|e| RendererError::Http {
                    url: url.clone(),
                    source: e,
                })?;
                let status = resp.status().as_u16();
                let content_type = resp
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                // Forward ALL response headers (lowercase keys) so the
                // SSR seam can mirror Cloudflare's response shape:
                // Cache-Control, Set-Cookie, Location, CORS, X-*, etc.
                // `reqwest::HeaderMap::iter()` yields one item per header
                // *value*, so multiple `Set-Cookie` entries each appear —
                // pushing into the ordered `Vec` preserves every one (see
                // the HttpResponseLike doc-comment).
                let mut headers: Vec<(String, String)> = Vec::with_capacity(resp.headers().len());
                for (name, value) in resp.headers().iter() {
                    if let Ok(v) = value.to_str() {
                        headers.push((name.as_str().to_ascii_lowercase(), v.to_string()));
                    }
                }
                let body = resp
                    .bytes()
                    .map_err(|e| RendererError::Http {
                        url: url.clone(),
                        source: e,
                    })?
                    .to_vec();
                Ok(HttpResponseLike {
                    status,
                    content_type,
                    headers,
                    body,
                })
            }
            #[cfg(feature = "direct-v8")]
            BackendHandle::EmbeddedV8 { guard } => {
                let host = guard
                    .host
                    .as_mut()
                    .expect("EmbeddedV8 host has been terminated; dispatch called after shutdown");
                host.dispatch_fetch(url_path)
            }
            BackendHandle::Stub { handler } => Ok(handler(url_path)),
        }
    }

    fn collect_logs(&mut self) -> String {
        match self {
            BackendHandle::Http { .. } => String::new(),
            #[cfg(feature = "direct-v8")]
            BackendHandle::EmbeddedV8 { guard } => guard.collect_logs(),
            BackendHandle::Stub { .. } => String::new(),
        }
    }

    fn terminate(&mut self) {
        match self {
            BackendHandle::Http { .. } => {}
            #[cfg(feature = "direct-v8")]
            BackendHandle::EmbeddedV8 { guard } => guard.terminate(),
            BackendHandle::Stub { .. } => {}
        }
    }
}

/// Inputs to [`render_all`].
#[derive(Debug, Clone)]
pub struct RendererInput {
    /// Path to the self-contained worker bundle. The bundle MUST be
    /// loadable as a workerd Module (`export default { fetch }`).
    /// In production this is the wrapped output of T3's bundler — the
    /// wrapper itself is generated by T7. The renderer only reads
    /// the path; it does not parse or modify the bundle.
    pub bundle_path: PathBuf,
    /// Companion `.map` next to the bundle. Used for stack-frame
    /// re-projection when the worker throws. May not exist when the
    /// caller ran the bundler in mock mode; the renderer tolerates a
    /// missing or unreadable file by skipping the re-projection
    /// (frames stay at `bundle.mjs:line:col`).
    pub sourcemap_path: PathBuf,
    /// Routes the bundle declares it can serve, from
    /// [`crate::bundler::BundlerOutput::manifest`]. Currently used for
    /// diagnostics only — the canonical list of *what to render* is
    /// `route_universe`. In a future iteration the renderer may
    /// cross-check that every prerendered URL maps to a declared route
    /// and produce a clearer error than a generic 404; that's
    /// out of scope for T6.
    pub manifest: BundleManifest,
    /// Where to write the SSG output. Created if missing.
    pub dist_dir: PathBuf,
    /// Project root directory. Required for resolving the `source_path`
    /// of static-HTML entries in `route_universe` — the renderer joins
    /// `project_root` with `entry.source_path` to read the verbatim body.
    pub project_root: PathBuf,
    /// Every concrete URL the build wants on disk, after `paths()`
    /// expansion. SSR-only entries (whose `route_key` maps to
    /// `prerender == false` in [`RendererInput::prerender_map`]) are
    /// quietly partitioned into the [`SsrManifest`] and skipped.
    pub route_universe: Vec<RouteUniverseEntry>,
    /// Page-route template → `prerender` flag. Default behaviour
    /// (page is SSG) corresponds to `true`. A missing key is treated
    /// as `true` so that pages whose frontmatter extraction failed
    /// don't silently disappear from the build output.
    pub prerender_map: BTreeMap<String, bool>,
    /// Where the renderer goes for HTTP. See [`Backend`].
    pub backend: Backend,
    /// Optional cap on per-request HTTP timeout. Defaults to 60s.
    /// Build-time SSR can be slow (CPU-bound JSX renders), so this
    /// is intentionally generous; the dev loop overrides via
    /// [`RendererStartInput::request_timeout`].
    pub request_timeout: Option<Duration>,
    /// Prod-only head-asset injection switch.
    ///
    /// When `Some`, every successful HTML response is post-processed
    /// before atomic-write: a stable `<link rel="stylesheet">` tag and
    /// any number of `<script type="module">` tags are spliced
    /// immediately before the page's `</head>`. When `None`, HTML is
    /// written byte-for-byte as the worker emitted it — matching dev's
    /// existing behaviour. See [`crate::head_inject`] for the
    /// rewrite contract (passthrough on missing close tag, idempotent
    /// against the exact tag bytes, etc.).
    ///
    /// Dev mode (via [`start`] / [`render_one`]) does **not** plumb
    /// this field — the dev pipeline runs without `CssRunner` /
    /// `IslandsRunner` and would otherwise ship references to assets
    /// the dev server never emits.
    pub prod_head_assets: Option<crate::head_inject::ProdHeadAssets>,
}

/// Inputs to [`start`] (dev-mode long-lived state).
#[derive(Debug, Clone)]
pub struct RendererStartInput {
    /// See [`RendererInput::bundle_path`].
    pub bundle_path: PathBuf,
    /// See [`RendererInput::sourcemap_path`].
    pub sourcemap_path: PathBuf,
    /// See [`Backend`].
    pub backend: Backend,
    /// Per-request HTTP timeout. Defaults to 30s in dev (faster fail
    /// for the watch loop) when `None`.
    pub request_timeout: Option<Duration>,
}

// ---------------------------------------------------------------------------
// Public types — output
// ---------------------------------------------------------------------------

/// Output of [`render_all`].
#[derive(Debug, Clone)]
pub struct RendererOutput {
    /// Absolute paths of every file the renderer wrote, in
    /// `route_universe` order. Empty if every route was SSR-only.
    /// Includes static-HTML pages emitted via Option B; see
    /// [`static_html_files_written`](Self::static_html_files_written)
    /// for the subset that must NOT receive post-processing.
    pub ssg_files_written: Vec<PathBuf>,
    /// Subset of `ssg_files_written` containing paths emitted from
    /// `.html` page sources via the static-asset copy-through path
    /// (RouteUniverseEntry::static_html). Downstream passes that
    /// mutate the dist output — production asset rewriting, link-base
    /// rewriting, sitemap inclusion — MUST skip these files per the
    /// v1 contract: `.html` pages are emitted verbatim and bypass
    /// all post-processing. Empty when no static-HTML routes ran.
    pub static_html_files_written: Vec<PathBuf>,
    /// SSR-only routes that the renderer deliberately skipped.
    /// T7 hands this to the runtime SSR adapter so a deployed worker
    /// knows which URLs to serve dynamically.
    pub ssr_manifest: SsrManifest,
    /// Diagnostic output from the embedded V8 host (console output
    /// captured during rendering). Empty when there was no output.
    pub runtime_logs: String,
}

/// Routes the build deliberately did NOT prerender.
///
/// Field shape is deliberately small — T7 picks it up and either
/// embeds it in a manifest the runtime adapter consults, or hands it
/// to a deployment helper that wires up dynamic-route handlers.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SsrManifest {
    /// SSR-only entries from the route universe.
    pub routes: Vec<SsrRouteEntry>,
}

/// A single SSR-only route.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SsrRouteEntry {
    /// Page-route template (the value of
    /// [`RouteUniverseEntry::route_key`]).
    pub route_key: String,
    /// Concrete URL the runtime handler should serve.
    pub url_path: String,
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Top-level error type.
///
/// Variants are deliberately narrow so T7 can pattern-match on
/// `RenderFailed` (the most common operator-facing variant) versus
/// infrastructure errors (`Io`, `EmbeddedV8`, …).
#[derive(Debug, Error)]
pub enum RendererError {
    /// I/O error around dist write or bundle read.
    #[error("renderer I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// HTTP layer (reqwest) failure independent of the worker — DNS,
    /// connection refused, etc.
    #[error("http request to {url} failed: {source}")]
    Http {
        url: String,
        #[source]
        source: reqwest::Error,
    },
    /// The worker returned a non-2xx response. `user_location` is
    /// populated when the source-map walk reached an authored file.
    #[error("render failed for {url} (status {status}): {}", render_failed_detail(
        body,
        user_location.as_deref(),
        internal_location.as_deref(),
        diagnostic.as_deref(),
    ))]
    RenderFailed {
        url: String,
        status: u16,
        body: String,
        /// `Some("pages/foo.tsx:42:10")` when the failing element's call
        /// site, or the first stack frame, maps to a project file whose
        /// content matches the map. Never a bundle offset or a staging path.
        user_location: Option<String>,
        /// Sanitized label of the first mapped frame that is not authored
        /// (`node_modules/…`, `external/…`, `<generated>/…`), kept as a
        /// debugging cause when no authored frame exists.
        internal_location: Option<String>,
        /// Structured zudo-react render diagnostic, when the worker emitted one.
        diagnostic: Option<Box<RenderDiagnostic>>,
    },
    /// The in-process V8 host encountered an infrastructure-level error
    /// (isolate crash, OOM, module load failure, etc.). Non-2xx responses
    /// from the bundle's `fetch` handler are surfaced as
    /// [`RendererError::RenderFailed`], not as this variant.
    #[error("embedded V8 host error: {0}")]
    EmbeddedV8(String),
    /// The bundle threw while it was loaded (module-scope code), and the
    /// first bundle frame maps to an authored file.
    #[error("embedded V8 host error: {message} — at {user_location}")]
    BundleLoadFailed {
        message: String,
        /// `pages/foo.tsx:3:7`, never a bundle offset.
        user_location: String,
    },
}

/// Structured fields of a zudo-react render failure, emitted by the SSR
/// router as one `[zfb-render-diagnostic] {json}` line in the debug host.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RenderDiagnostic {
    pub code: String,
    /// Structural element/component path, independent of any source span.
    pub path: String,
    pub component: String,
    #[serde(default)]
    pub spelling: Option<PropSpelling>,
    #[serde(default)]
    pub site: Option<RenderSite>,
}

impl RenderDiagnostic {
    /// One searchable line in the `[zudo-react] CODE phase component path:
    /// message` shape the client reporter prints (#3378). Every field is
    /// reduced to runtime-shaped identifiers, so worker-supplied text can
    /// never inject control characters, paths, props or markup.
    pub fn summary_line(&self) -> String {
        let code = if is_code(&self.code) {
            self.code.as_str()
        } else {
            "ZR_UNKNOWN"
        };
        let component = if self.component == "static render" {
            "static-render"
        } else if is_identifier(&self.component) {
            self.component.as_str()
        } else {
            "[component]"
        };
        let path = if is_render_path(&self.path) {
            self.path.as_str()
        } else {
            "[path]"
        };
        let message = match &self.spelling {
            Some(PropSpelling {
                name,
                suggestion: Some(suggestion),
            }) if is_prop_name(name) && is_prop_name(suggestion) => {
                format!("use `{suggestion}` instead of `{name}`")
            }
            Some(PropSpelling { name, .. }) if is_prop_name(name) => {
                format!("`{name}` is not a supported spelling")
            }
            _ => "render failed".to_string(),
        };
        format!("[zudo-react] {code} render {component} {path}: {message}")
    }
}

fn is_code(value: &str) -> bool {
    value.strip_prefix("ZR_").is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    })
}

fn is_identifier(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_' || b == b'$')
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'.' | b'-'))
}

fn is_render_path(value: &str) -> bool {
    let Some(mut rest) = value.strip_prefix("root") else {
        return false;
    };
    while let Some(index) = rest.strip_prefix('[') {
        let Some((digits, tail)) = index.split_once(']') else {
            return false;
        };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        rest = tail;
    }
    rest.is_empty()
}

fn is_prop_name(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b':' | b'.' | b'-'))
}

/// `RenderFailed`'s detail: for a structured diagnostic, the summary line and
/// the authored span (or internal cause) come first and the worker's message
/// with its generated-bundle stack follows; otherwise the body as before.
fn render_failed_detail(
    body: &str,
    user_location: Option<&str>,
    internal_location: Option<&str>,
    diagnostic: Option<&RenderDiagnostic>,
) -> String {
    let location = match (user_location, internal_location) {
        (Some(l), _) => format!(" — at {l}"),
        (None, Some(l)) => format!(" — internal frame {l}"),
        (None, None) => String::new(),
    };
    match diagnostic {
        Some(diagnostic) => format!("{}{location}\n{body}", diagnostic.summary_line()),
        None => format!("{body}{location}"),
    }
}

/// The authored prop spelling a diagnostic rejected, plus the supported
/// spelling when one exists.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PropSpelling {
    pub name: String,
    #[serde(default)]
    pub suggestion: Option<String>,
}

/// Where the failing description was created.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum RenderSite {
    /// Compiler metadata (`jsxDEV` source), relative to the bundler's
    /// project mirror.
    Source {
        file: String,
        line: u32,
        column: u32,
    },
    /// Generated-bundle position of the `jsx()` call. Authored only after
    /// source-map projection.
    Generated {
        specifier: String,
        line: u32,
        column: u32,
    },
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Render the entire SSG portion of `route_universe` to disk.
///
/// Constructs the embedded V8 host (or uses the supplied HTTP base URL),
/// drives the request loop, writes files, tears the backend down. Always
/// cleans up on error or panic via the guard's drop impl.
pub fn render_all(input: RendererInput) -> Result<RendererOutput, RendererError> {
    let RendererInput {
        bundle_path,
        sourcemap_path,
        manifest: _manifest,
        dist_dir,
        project_root,
        route_universe,
        prerender_map,
        backend,
        request_timeout,
        prod_head_assets,
    } = input;

    fs::create_dir_all(&dist_dir).map_err(|e| RendererError::Io {
        path: dist_dir.clone(),
        source: e,
    })?;

    // Partition: SSG (render now) vs SSR (defer to runtime).
    let mut ssg_routes: Vec<RouteUniverseEntry> = Vec::new();
    let mut ssr_routes: Vec<SsrRouteEntry> = Vec::new();
    for entry in route_universe {
        let prerender = prerender_map.get(&entry.route_key).copied().unwrap_or(true);
        if prerender {
            ssg_routes.push(entry);
        } else {
            ssr_routes.push(SsrRouteEntry {
                route_key: entry.route_key,
                url_path: entry.url_path,
            });
        }
    }

    let timeout = request_timeout.unwrap_or(Duration::from_secs(60));
    let expected_inner_bundle_basename = inner_bundle_basename(&bundle_path);
    let mut handle = match launch(&backend, &bundle_path, timeout) {
        Ok(handle) => handle,
        Err(err) => {
            return Err(locate_bundle_load_failure(
                err,
                &sourcemap_path,
                &expected_inner_bundle_basename,
                &project_root,
            ))
        }
    };
    let sourcemap = LazySourceMap::deferred(sourcemap_path);

    let mut written: Vec<PathBuf> = Vec::with_capacity(ssg_routes.len());
    let mut static_html_written: Vec<PathBuf> = Vec::new();
    let mut last_err: Option<RendererError> = None;
    for entry in &ssg_routes {
        match render_one_inner(
            &mut handle,
            entry,
            &dist_dir,
            &project_root,
            &sourcemap,
            &expected_inner_bundle_basename,
            prod_head_assets.as_ref(),
            false,
        ) {
            Ok(path) => {
                if entry.static_html {
                    static_html_written.push(path.clone());
                }
                written.push(path);
            }
            Err(e) => {
                last_err = Some(e);
                break;
            }
        }
    }

    let logs = handle.collect_logs();
    handle.terminate();
    drop(handle);

    if let Some(err) = last_err {
        // The worker's console lines already reached stderr live through
        // the host's passthrough; printing the buffer again doubled them.
        return Err(err);
    }

    Ok(RendererOutput {
        ssg_files_written: written,
        static_html_files_written: static_html_written,
        ssr_manifest: SsrManifest { routes: ssr_routes },
        runtime_logs: logs,
    })
}

/// Long-lived dev-mode renderer state.
///
/// Owns the backend handle (embedded V8 host or existing HTTP server)
/// and the parsed sourcemap. Use [`start`] to construct, [`render_one`]
/// to drive a single route, [`shutdown`] to tear down cleanly. Drop
/// also tears down (idempotent) so a panicking dev loop still cleans up.
pub struct RendererState {
    sourcemap: LazySourceMap,
    handle: BackendHandle,
    /// Basename of the inner bundle module (e.g. `"bundle.mjs"`), derived
    /// from `bundle_path` at [`start`]. Frame candidates whose specifier
    /// doesn't match this basename are excluded from re-projection — see
    /// [`reproject_first_frame`]. Not part of the public input types: the
    /// dev content-trace wrapper module (a separately-numbered `.mjs`, see
    /// issue #1712) throws its own small `line:col` frames that must never
    /// be mistaken for a bundle location.
    expected_inner_bundle_basename: String,
}

impl std::fmt::Debug for RendererState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RendererState")
            .field("has_sourcemap", &self.sourcemap.is_loaded_and_present())
            .field("handle", &self.handle)
            .field(
                "expected_inner_bundle_basename",
                &self.expected_inner_bundle_basename,
            )
            .finish()
    }
}

impl std::fmt::Debug for BackendHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BackendHandle::Http { base_url, .. } => {
                write!(f, "BackendHandle::Http {{ base_url: {base_url:?} }}")
            }
            #[cfg(feature = "direct-v8")]
            BackendHandle::EmbeddedV8 { .. } => write!(f, "BackendHandle::EmbeddedV8 {{ .. }}"),
            BackendHandle::Stub { .. } => write!(f, "BackendHandle::Stub {{ .. }}"),
        }
    }
}

impl RendererState {
    /// The base URL of the running HTTP server (e.g.
    /// `http://127.0.0.1:54321/`). Returns `None` for
    /// `Backend::EmbeddedV8` and `Backend::Stub`, where there is no
    /// HTTP server. Use this with [`Backend::Existing`] to reuse the
    /// same server for a subsequent [`render_all`] call.
    pub fn base_url(&self) -> Option<&str> {
        match &self.handle {
            BackendHandle::Http { base_url, .. } => Some(base_url),
            _ => None,
        }
    }

    /// cli-4: a request-time response that zfb-runtime produced for a page
    /// that failed (a plain-text 5xx whose body starts with its
    /// `[zfb-runtime] ` prefix), as the error a failed prerender gives. `None`
    /// for anything else, a 500 the page returned itself included.
    pub fn runtime_render_failure(
        &self,
        url_path: &str,
        status: u16,
        content_type: &str,
        body: &[u8],
        project_root: &Path,
    ) -> Option<RendererError> {
        let plain_text = content_type
            .split(';')
            .next()
            .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/plain"));
        if status < 500 || !plain_text || !body.starts_with(RUNTIME_ERROR_PREFIX.as_bytes()) {
            return None;
        }
        Some(failed_render_error(
            url_path.to_string(),
            status,
            body,
            &self.sourcemap,
            &self.expected_inner_bundle_basename,
            project_root,
        ))
    }

    /// Borrow the embedded V8 host mutably so callers can dispatch
    /// fetch requests directly (e.g. from `eval_deferred_paths`).
    ///
    /// Returns `None` when the backend is not `EmbeddedV8` (i.e. when
    /// it is `Http` or `Stub`), or when the host has already been
    /// terminated via [`shutdown`].
    ///
    /// Gated behind `direct-v8` (issue #371, sub-task 4.1a). When the
    /// feature is off the embedded V8 backend is unavailable and this
    /// accessor does not exist.
    ///
    /// Console-capture note (issue #700): dispatches made directly
    /// through this accessor (the dev SSR seam, `paths()` evaluation)
    /// accumulate worker console output in the host's capped buffer
    /// until the next drain — [`render_one`] drains after every
    /// dev-mode page render. Callers that dispatch heavily outside
    /// `render_one` can call
    /// [`EmbeddedV8Host::drain_console_logs`] themselves.
    #[cfg(feature = "direct-v8")]
    pub fn embedded_v8_host_mut(&mut self) -> Option<&mut dyn EmbeddedV8Host> {
        match &mut self.handle {
            BackendHandle::EmbeddedV8 { guard } => guard
                .host
                .as_deref_mut()
                .map(|h| h as &mut dyn EmbeddedV8Host),
            _ => None,
        }
    }
}

/// Turn a bundle-load failure whose first bundle frame maps to an authored
/// file into [`RendererError::BundleLoadFailed`]; other errors pass through.
fn locate_bundle_load_failure(
    err: RendererError,
    sourcemap_path: &Path,
    expected_inner_bundle_basename: &str,
    project_root: &Path,
) -> RendererError {
    let RendererError::EmbeddedV8(message) = &err else {
        return err;
    };
    if !message.starts_with("bundle load failed") {
        return err;
    }
    let Some(sm) = load_sourcemap(sourcemap_path) else {
        return err;
    };
    match reproject_first_frame(message, &sm, expected_inner_bundle_basename, project_root).authored
    {
        Some(user_location) => RendererError::BundleLoadFailed {
            message: message.clone(),
            user_location,
        },
        None => err,
    }
}

/// Start the dev-mode renderer.
pub fn start(input: RendererStartInput) -> Result<RendererState, RendererError> {
    start_with(input, false)
}

/// [`start`] for a one-shot build, where the bundle map stays in place
/// until the state is dropped: the map is read only when a page fails.
pub fn start_for_build(input: RendererStartInput) -> Result<RendererState, RendererError> {
    start_with(input, true)
}

fn start_with(
    input: RendererStartInput,
    defer_sourcemap: bool,
) -> Result<RendererState, RendererError> {
    let RendererStartInput {
        bundle_path,
        sourcemap_path,
        backend,
        request_timeout,
    } = input;
    let timeout = request_timeout.unwrap_or(Duration::from_secs(30));
    let expected_inner_bundle_basename = inner_bundle_basename(&bundle_path);
    let handle = launch(&backend, &bundle_path, timeout)?;
    let sourcemap = if defer_sourcemap {
        LazySourceMap::deferred(sourcemap_path)
    } else {
        LazySourceMap::eager(sourcemap_path)
    };
    Ok(RendererState {
        sourcemap,
        handle,
        expected_inner_bundle_basename,
    })
}

/// Drive one route against an existing dev-mode state and write it to
/// disk under `dist_dir`.
pub fn render_one(
    state: &mut RendererState,
    entry: &RouteUniverseEntry,
    dist_dir: &Path,
    project_root: &Path,
) -> Result<PathBuf, RendererError> {
    fs::create_dir_all(dist_dir).map_err(|e| RendererError::Io {
        path: dist_dir.to_path_buf(),
        source: e,
    })?;
    let result = render_one_inner(
        &mut state.handle,
        entry,
        dist_dir,
        project_root,
        &state.sourcemap,
        &state.expected_inner_bundle_basename,
        // Dev mode never injects prod head assets — see the
        // `prod_head_assets` field doc on `RendererInput`.
        None,
        // The dev server's writes keep their fsync.
        true,
    );
    // Drain the console-capture buffer after every dev-mode render so a
    // long-lived session does not pin stale logs at the buffer cap
    // (which would silently stop capturing fresh ones — issue #700).
    // The lines already reached stderr live via the host's console
    // passthrough, so the drained copy is not printed again.
    let _ = state.handle.collect_logs();
    result
}

/// Tear the dev-mode renderer down. Idempotent — calling on an
/// already-shut-down state is a no-op.
pub fn shutdown(state: RendererState) -> Result<(), RendererError> {
    let RendererState { mut handle, .. } = state;
    handle.terminate();
    Ok(())
}

/// Reload the dev-mode renderer against a (possibly new) bundle.
///
/// The old embedded V8 isolate is dropped (destroyed) and a new one is
/// created from the new bundle path. The "destroy + recreate" pattern is
/// the simplest correct approach; module-re-evaluation as a hot-reload
/// optimisation is out of scope for this epic.
///
/// **Reload latency expectation:** the embedded V8 host destroy + recreate
/// is expected to take 200–800 ms per bundle because every reload
/// re-parses the bundle. This is accepted for v1.
///
/// Callers should invoke this whenever a TSX page edit, a layout edit, or
/// an exported handler change has rebuilt the worker bundle on disk —
/// typically driven from the dev pipeline's reload-renderer hook (see
/// [`crate::pipeline::BuildContext::reload_renderer`]).
///
/// The returned [`RendererState`] takes ownership of the new backend. The
/// previous state is consumed by value to make the "old backend is gone"
/// invariant statically obvious.
///
/// `request_timeout` defaults to 30s when `None` (same as [`start`]).
///
/// On `Backend::Existing`, this is effectively a no-op restart: it
/// rebuilds the [`reqwest`] client and re-reads the source map without
/// touching any host. That keeps the dev pipeline's "always reload before
/// render" code path correct under the `Backend::Stub` test path too.
pub fn reload(
    previous: RendererState,
    input: RendererStartInput,
) -> Result<RendererState, RendererError> {
    // Dropping the previous state via `shutdown` happens first so the old
    // backend is fully torn down before we construct the new one. With
    // `Backend::Existing` the call is a cheap no-op. With `Backend::EmbeddedV8`
    // it drops the V8 isolate synchronously before the new one is created.
    shutdown(previous)?;
    start(input)
}

// ---------------------------------------------------------------------------
// Internals — request loop
// ---------------------------------------------------------------------------

fn build_http_client(timeout: Duration) -> Result<reqwest::blocking::Client, RendererError> {
    // `reqwest::blocking::Client::builder().build()` spins up its own
    // dedicated tokio runtime under the hood and synchronously waits
    // on it. When the surrounding code is itself running inside an
    // async runtime (zfb's CLI uses `tokio::main` to drive
    // `commands::build::run`), the inner runtime's drop path panics
    // with `Cannot drop a runtime in a context where blocking is not
    // allowed`. Constructing the client on a fresh OS thread gives
    // reqwest a clean, runtime-free environment.
    std::thread::scope(|s| {
        s.spawn(|| {
            reqwest::blocking::Client::builder()
                .timeout(timeout)
                // We hit 127.0.0.1; no system proxy can reach
                // loopback usefully and would only ever break the
                // build.
                .no_proxy()
                .build()
        })
        .join()
        .expect("client-builder thread panicked")
    })
    .map_err(|e| RendererError::Http {
        url: "<client-builder>".into(),
        source: e,
    })
}

/// Dispatch one route request through `handle` and write the result to
/// disk. Works uniformly across HTTP (existing server), embedded V8,
/// and stub backends.
///
/// Static-HTML routes (`entry.static_html == true`) bypass the backend
/// entirely. The source file is read from disk
/// (`project_root.join(source_path)`), YAML frontmatter is stripped, and
/// the remaining body is written verbatim. Head injection and source-map
/// re-projection do not apply to these routes.
#[allow(clippy::too_many_arguments)]
fn render_one_inner(
    handle: &mut BackendHandle,
    entry: &RouteUniverseEntry,
    dist_dir: &Path,
    project_root: &Path,
    sourcemap: &LazySourceMap,
    expected_inner_bundle_basename: &str,
    prod_head_assets: Option<&crate::head_inject::ProdHeadAssets>,
    sync_writes: bool,
) -> Result<PathBuf, RendererError> {
    let write = if sync_writes {
        crate::atomic::atomic_write
    } else {
        crate::atomic::atomic_write_rebuildable
    };
    // Validate `output_path` before joining: the value comes from the
    // route universe (router + page modules), but a malformed entry
    // could carry an absolute or `..`-escaping relative path. Reject
    // those at the write boundary so a hostile or buggy page module
    // cannot corrupt files outside dist.
    let dest = crate::atomic::validate_output_path(dist_dir, &entry.output_path).map_err(|e| {
        RendererError::Io {
            path: entry.output_path.clone(),
            source: std::io::Error::new(std::io::ErrorKind::InvalidInput, e.to_string()),
        }
    })?;

    if entry.static_html {
        // Option B bypass: read the source file and emit its body verbatim.
        // Head injection and post-processing do not apply.
        let src_path = match &entry.source_path {
            Some(p) => project_root.join(p),
            None => {
                return Err(RendererError::Io {
                    path: entry.output_path.clone(),
                    source: std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "static_html route is missing source_path",
                    ),
                });
            }
        };
        let raw = fs::read_to_string(&src_path).map_err(|e| RendererError::Io {
            path: src_path.clone(),
            source: e,
        })?;
        let body = strip_static_html_frontmatter(&raw);
        // Static-HTML routes are a documented verbatim bypass: the source
        // body is written as-is (frontmatter stripped) with no
        // post-processing. We intentionally do NOT inject a doctype here —
        // a user-authored `.html` page that omits one did so deliberately.
        // Issue #524 concerns the framework-rendered pages below, not this
        // bypass.
        write(&dest, body.as_bytes()).map_err(|e| RendererError::Io {
            path: dest.clone(),
            source: std::io::Error::other(format!("{e:#}")),
        })?;
        return Ok(dest);
    }

    // R2 (#5276): a host error such as a stopped endless loop names the
    // page it was rendering.
    let resp = handle
        .dispatch(&entry.url_path)
        .map_err(|error| match error {
            RendererError::EmbeddedV8(message) => RendererError::EmbeddedV8(format!(
                "rendering {} (route {}): {message}",
                entry.url_path, entry.route_key
            )),
            other => other,
        })?;
    let status = resp.status;
    // Whether this response is HTML — read the media type before the
    // `;`-delimited parameters (e.g. `text/html; charset=utf-8`). The
    // framework runtime defaults page responses to `text/html`
    // (see zfb-runtime's DEFAULT_CONTENT_TYPE), so HTML pages reliably
    // carry it. Used to gate the doctype prepend below.
    let is_html_response = resp
        .content_type
        .split(';')
        .next()
        .map(|m| m.trim().eq_ignore_ascii_case("text/html"))
        .unwrap_or(false);
    let body = resp.body;

    // The URL used in error messages is the rendered path. For HTTP
    // backends the full URL is available inside `BackendHandle::Http`;
    // for EmbeddedV8 / Stub we synthesise one for readability.
    let url_for_err = entry.url_path.clone();

    if !(200..300).contains(&status) {
        return Err(failed_render_error(
            url_for_err,
            status,
            &body,
            sourcemap,
            expected_inner_bundle_basename,
            project_root,
        ));
    }
    // Two host-side rewrites run here, both UTF-8-only — binary payloads
    // (rare — favicons via the route universe, etc.) bypass and are
    // written verbatim. `from_utf8` on bytes the client returned is cheap
    // because `reqwest` does not validate.
    //
    // 1. Prod-only head injection: when `prod_head_assets` is `Some` the
    //    helper splices `<link>` / `<script type="module">` tags before
    //    `</head>`. Dev mode (no `prod_head_assets`) and non-HTML output
    //    (no `</head>`) round-trip unchanged.
    // 2. HTML5 doctype prepend (issue #524): runs in BOTH build and dev so
    //    every served page leaves quirks mode. Gated on `text/html`
    //    responses so non-HTML output (`feed.xml`, `text/plain`, etc.) is
    //    never touched even if its body happens to start with `<html`;
    //    `needs_html5_doctype` further skips bodies that already declare a
    //    doctype, so it never doubles.
    let written_bytes: std::borrow::Cow<'_, [u8]> = match std::str::from_utf8(&body) {
        Ok(text) => {
            let injected: std::borrow::Cow<'_, str> = match prod_head_assets {
                Some(assets) if !assets.is_empty() => {
                    crate::head_inject::inject_prod_head_assets(text, assets)
                }
                _ => std::borrow::Cow::Borrowed(text),
            };
            if is_html_response && crate::head_inject::needs_html5_doctype(&injected) {
                std::borrow::Cow::Owned(
                    format!("{}{injected}", crate::head_inject::HTML5_DOCTYPE_PREFIX).into_bytes(),
                )
            } else {
                match injected {
                    std::borrow::Cow::Owned(s) => std::borrow::Cow::Owned(s.into_bytes()),
                    std::borrow::Cow::Borrowed(_) => std::borrow::Cow::Borrowed(body.as_ref()),
                }
            }
        }
        Err(_) => std::borrow::Cow::Borrowed(body.as_ref()),
    };
    // Atomic write is consistent with both pipelines (dev and prod) and
    // prevents a half-written .html file from being observed if the
    // process is killed mid-write. atomic_write also creates the parent
    // directory internally, so we don't need a separate
    // `create_dir_all` call.
    write(&dest, &written_bytes).map_err(|e| RendererError::Io {
        path: dest.clone(),
        source: std::io::Error::other(format!("{e:#}")),
    })?;
    Ok(dest)
}

/// Strip YAML frontmatter from a `.html` source file, returning the body.
///
/// The frontmatter block is delimited by `---` on its own line at the
/// very start of the file (after an optional BOM). The body starts on the
/// line immediately after the closing `---`. If no frontmatter is present,
/// the entire input is returned unchanged.
fn strip_static_html_frontmatter(input: &str) -> &str {
    let s = input.trim_start_matches('\u{feff}');
    if !s.starts_with("---") {
        return input;
    }
    // The opening `---` must be followed by a newline (not `---foo`).
    let after_open = &s["---".len()..];
    let after_newline = if let Some(rest) = after_open.strip_prefix('\n') {
        rest
    } else if let Some(rest) = after_open.strip_prefix("\r\n") {
        rest
    } else {
        return input;
    };
    // Scan for closing `---` on its own line.
    let mut search = after_newline;
    while let Some(pos) = search.find("---") {
        let before = &search[..pos];
        // Must be at the start of a line.
        if before.is_empty() || before.ends_with('\n') {
            let rest = &search[pos + 3..];
            // After `---` must come a newline or end of input.
            if rest.is_empty() {
                return "";
            }
            if let Some(body) = rest.strip_prefix('\n') {
                return body;
            }
            if let Some(body) = rest.strip_prefix("\r\n") {
                return body;
            }
            // `---` followed by non-newline is not a closing marker;
            // advance past it and keep searching. Step by a whole UTF-8
            // char (not one byte): the byte after `---` may begin a
            // multibyte sequence (e.g. `---é`), and `&rest[1..]` would
            // slice mid-character and panic.
            let step = rest.chars().next().map_or(1, |c| c.len_utf8());
            if rest.len() > step {
                search = &rest[step..];
            } else {
                break;
            }
        } else {
            // `---` not at line start; advance past it.
            if search.len() > pos + 1 {
                search = &search[pos + 1..];
            } else {
                break;
            }
        }
    }
    // No closing marker found — return entire input.
    input
}

fn join_url(base: &str, path: &str) -> String {
    let base = base.trim_end_matches('/');
    if path.starts_with('/') {
        format!("{base}{path}")
    } else {
        format!("{base}/{path}")
    }
}

// ---------------------------------------------------------------------------
// Internals — embedded V8 guard
// ---------------------------------------------------------------------------

/// RAII guard for an in-process V8 host.
///
/// Dropping the `Box<dyn EmbeddedV8Host>` destroys the V8 isolate
/// synchronously. The guard's sole responsibility is ensuring the host
/// is dropped (and thus the isolate destroyed) even on panic.
///
/// `terminate()` is idempotent — calling it after the host has already
/// been taken out is a no-op.
///
/// Gated behind `direct-v8` (issue #371, sub-task 4.1a) — when V8 is off
/// there is no isolate to guard.
#[cfg(feature = "direct-v8")]
struct EmbeddedV8Guard {
    host: Option<Box<dyn EmbeddedV8Host>>,
}

#[cfg(feature = "direct-v8")]
impl EmbeddedV8Guard {
    fn new(host: Box<dyn EmbeddedV8Host>) -> Self {
        Self { host: Some(host) }
    }

    fn terminate(&mut self) {
        // Drops the V8 isolate synchronously. Subsequent dispatch calls
        // through BackendHandle::EmbeddedV8 will find `guard.host = None`
        // and panic — that is intentional: terminate() is only called at
        // shutdown, never during active rendering.
        self.host.take();
    }

    /// Collect diagnostic output from the host by draining its
    /// console-capture buffer ([`EmbeddedV8Host::drain_console_logs`]).
    /// Returns an empty string when the host has already been
    /// terminated or when it produced no output.
    fn collect_logs(&mut self) -> String {
        match self.host.as_mut() {
            Some(host) => host.drain_console_logs(),
            None => String::new(),
        }
    }
}

#[cfg(feature = "direct-v8")]
impl Drop for EmbeddedV8Guard {
    fn drop(&mut self) {
        self.terminate();
    }
}

/// Construct the active [`BackendHandle`] for this render job.
///
/// For `Backend::Existing` this creates the reqwest client only.
/// For `EmbeddedV8` it calls the user-supplied factory to construct the
/// in-process V8 host. For `Stub` it simply wraps the closure.
fn launch(
    backend: &Backend,
    #[cfg_attr(not(feature = "direct-v8"), allow(unused_variables))] bundle_path: &Path,
    timeout: Duration,
) -> Result<BackendHandle, RendererError> {
    match backend {
        Backend::Existing { base_url } => {
            let client = build_http_client(timeout)?;
            Ok(BackendHandle::Http {
                base_url: base_url.clone(),
                client,
            })
        }
        #[cfg(feature = "direct-v8")]
        Backend::EmbeddedV8 { host_factory } => {
            // Resolve the bundle path to an absolute path before calling
            // the factory, so the factory impl never needs to handle
            // relative paths.
            let abs_bundle = if bundle_path.is_absolute() {
                bundle_path.to_path_buf()
            } else {
                std::env::current_dir()
                    .map_err(|e| RendererError::Io {
                        path: bundle_path.to_path_buf(),
                        source: e,
                    })?
                    .join(bundle_path)
            };
            let host = host_factory(&abs_bundle)?;
            let guard = EmbeddedV8Guard::new(host);
            Ok(BackendHandle::EmbeddedV8 { guard })
        }
        Backend::Stub { handler } => Ok(BackendHandle::Stub {
            handler: handler.clone(),
        }),
    }
}

// ---------------------------------------------------------------------------
// Internals — sourcemap re-projection
// ---------------------------------------------------------------------------

/// A parsed bundle map plus the directory its relative `sources` resolve from.
struct LoadedSourceMap {
    map: sourcemap::SourceMap,
    dir: PathBuf,
}

/// A bundle map read on first use. Only a failing page needs it, and the
/// map of a large site is tens of megabytes.
struct LazySourceMap {
    path: PathBuf,
    map: std::sync::OnceLock<Option<LoadedSourceMap>>,
}

impl LazySourceMap {
    fn deferred(path: PathBuf) -> Self {
        Self {
            path,
            map: std::sync::OnceLock::new(),
        }
    }

    /// For a caller that must read the map now, because the file at `path`
    /// may be replaced while this value lives (the dev server).
    fn eager(path: PathBuf) -> Self {
        let map = std::sync::OnceLock::from(load_sourcemap(&path));
        Self { path, map }
    }

    fn get(&self) -> Option<&LoadedSourceMap> {
        self.map.get_or_init(|| load_sourcemap(&self.path)).as_ref()
    }

    fn is_loaded_and_present(&self) -> bool {
        matches!(self.map.get(), Some(Some(_)))
    }
}

fn load_sourcemap(path: &Path) -> Option<LoadedSourceMap> {
    let raw = fs::read(path).ok()?;
    let map = sourcemap::SourceMap::from_reader(raw.as_slice()).ok()?;
    let dir = absolute_path(path.parent().unwrap_or(Path::new("")));
    Some(LoadedSourceMap { map, dir })
}

/// The error for a failed render response: its structured diagnostic and
/// first frame mapped to an authored `file:line:col` when possible.
fn failed_render_error(
    url_for_err: String,
    status: u16,
    body: &[u8],
    sourcemap: &LazySourceMap,
    expected_inner_bundle_basename: &str,
    project_root: &Path,
) -> RendererError {
    let (body_str, diagnostic) = split_render_diagnostic(&String::from_utf8_lossy(body));
    // A render diagnostic is thrown inside the renderer, so its stack
    // frames never locate the authored element; only its site can. The
    // first mapped frame stays available as the internal debugging cause.
    let sourcemap = sourcemap.get();
    let projection = sourcemap.map(|sm| {
        reproject_first_frame(&body_str, sm, expected_inner_bundle_basename, project_root)
    });
    let (user_location, internal_location) = match (&diagnostic, projection) {
        (Some(diagnostic), projection) => match diagnostic.site.as_ref().and_then(|site| {
            authored_site(
                site,
                sourcemap,
                expected_inner_bundle_basename,
                project_root,
            )
        }) {
            Some(location) => (Some(location), None),
            None => (None, projection.and_then(|p| p.internal)),
        },
        (None, Some(Projection { authored, internal })) => {
            let internal = if authored.is_some() { None } else { internal };
            (authored, internal)
        }
        (None, None) => (None, None),
    };
    RendererError::RenderFailed {
        url: url_for_err,
        status,
        body: body_str,
        user_location,
        internal_location,
        diagnostic,
    }
}

/// Prefix of every error body zfb-runtime's router writes itself.
const RUNTIME_ERROR_PREFIX: &str = "[zfb-runtime] ";

/// Line prefix the SSR router (`zfb-runtime`'s `router.ts`) uses for the
/// structured render diagnostic it appends to a failed render's body.
const RENDER_DIAGNOSTIC_PREFIX: &str = "[zfb-render-diagnostic] ";

/// Remove the structured diagnostic line from `body` and parse it. An
/// unparsable line stays in the body untouched.
fn split_render_diagnostic(body: &str) -> (String, Option<Box<RenderDiagnostic>>) {
    let marker = format!("\n{RENDER_DIAGNOSTIC_PREFIX}");
    let Some(start) = body.rfind(&marker) else {
        return (body.to_string(), None);
    };
    let json_start = start + marker.len();
    let end = body[json_start..]
        .find('\n')
        .map_or(body.len(), |offset| json_start + offset);
    match serde_json::from_str(&body[json_start..end]) {
        Ok(diagnostic) => (
            format!("{}{}", &body[..start], &body[end..]),
            Some(diagnostic),
        ),
        Err(_) => (body.to_string(), None),
    }
}

/// Resolve a diagnostic's site to an authored `file:line:col`, or `None`
/// when it cannot be attributed to a verified project file.
fn authored_site(
    site: &RenderSite,
    sourcemap: Option<&LoadedSourceMap>,
    expected_inner_bundle_basename: &str,
    project_root: &Path,
) -> Option<String> {
    match site {
        RenderSite::Source { file, line, column } => {
            if project_root.as_os_str().is_empty() {
                return None;
            }
            let path = normalize_path_lexical(&absolute_path(project_root).join(file));
            match classify_path(&path, None, project_root) {
                FrameOrigin::Authored(rel) => Some(format!("{rel}:{line}:{column}")),
                FrameOrigin::Internal(_) => None,
            }
        }
        RenderSite::Generated {
            specifier,
            line,
            column,
        } => {
            if specifier_basename(&percent_decode(specifier)) != expected_inner_bundle_basename {
                return None;
            }
            let sm = sourcemap?;
            let token = sm
                .map
                .lookup_token(line.saturating_sub(1), column.saturating_sub(1))?;
            // A token from an earlier generated line would be a guess, not
            // the call's own mapping.
            if token.get_dst_line() != line.saturating_sub(1) {
                return None;
            }
            match project_token(&token, sm, project_root)? {
                FrameOrigin::Authored(location) => Some(location),
                FrameOrigin::Internal(_) => None,
            }
        }
    }
}

/// Basename of the inner bundle module (e.g. `bundle_path` =
/// `dist/.zfb-dev/bundle-a1b2.mjs` → `"bundle-a1b2.mjs"`), used to filter
/// stack frames during re-projection. Falls back to `"bundle.mjs"` when
/// `bundle_path` has no file-name component (e.g. `""` or `/`), matching the
/// `zfb` crate's `inner_bundle_specifier` helper — the seam that registers the
/// inner bundle under `file:///zfb/bundle.mjs` for that same degenerate path,
/// so a frame produced against it still resolves.
fn inner_bundle_basename(bundle_path: &Path) -> String {
    bundle_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("bundle.mjs")
        .to_string()
}

/// The final `/`-delimited (or `\`-delimited, for Windows-style paths)
/// segment of a frame specifier — e.g. `file:///zfb/bundle.mjs` →
/// `"bundle.mjs"`. Specifiers with no separator (a bare `"bundle.mjs"` or
/// `"bundle"`) are returned unchanged.
fn specifier_basename(specifier: &str) -> &str {
    specifier.rsplit(['/', '\\']).next().unwrap_or(specifier)
}

/// Decode `%XX` escapes. `zfb_render::embedded_v8::synthesise_specifier`
/// percent-encodes bytes outside its safe set (spaces, `#`, `%`,
/// non-ASCII, …) when it turns a bundle basename into a `file:///zfb/…`
/// specifier for V8 stack frames — so a raw basename like `"bundle #1.mjs"`
/// is printed back as `"bundle%20%231.mjs"`. `expected_inner_bundle_basename`
/// is always the undecoded filesystem name, so the basename comparison in
/// [`reproject_first_frame`] must decode the frame's specifier first or a
/// genuine inner-bundle frame with such a byte would never match.
fn percent_decode(s: &str) -> Cow<'_, str> {
    if !s.as_bytes().contains(&b'%') {
        return Cow::Borrowed(s);
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (hi, lo) {
                out.push(((hi << 4) | lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    match String::from_utf8(out) {
        Ok(decoded) => Cow::Owned(decoded),
        Err(_) => Cow::Borrowed(s),
    }
}

/// Walk the response body's `bundle.mjs:LINE:COL` style frames and
/// re-project them through the source map. `authored` is the first frame
/// that lands in a verified project file (`"<source>:line:col"`, 1-based);
/// `internal` is the first non-authored frame before it, sanitized so
/// staging tempdirs and local absolute paths never reach the user.
///
/// `expected_inner_bundle_basename` (see [`inner_bundle_basename`])
/// filters candidates to those whose own specifier resolves to the
/// same basename. Once the dev content-trace wrapper became a
/// separately-numbered ESM module (`file:///zfb/__zfb_dev_content_trace_wrapper.mjs`,
/// issue #1712), a wrapper-thrown error's small `line:col` could
/// otherwise spuriously resolve against the inner bundle's sourcemap —
/// mis-attributing a wrapper bug to a bogus inner-bundle location.
fn reproject_first_frame(
    body: &str,
    sm: &LoadedSourceMap,
    expected_inner_bundle_basename: &str,
    project_root: &Path,
) -> Projection {
    // Walk every candidate frame, not just the first parsed one: the
    // first frame in a workerd traceback is often `at fetch
    // (worker.js:1:1)` (the synthetic harness entry), not the user's
    // code.
    let mut projection = Projection::default();
    let frames = find_frame_candidates(body).into_iter().filter(|cap| {
        let decoded = percent_decode(&cap.specifier);
        specifier_basename(&decoded) == expected_inner_bundle_basename
    });
    for cap in frames {
        let Some(token) = sm
            .map
            .lookup_token(cap.line.saturating_sub(1), cap.col.saturating_sub(1))
        else {
            continue;
        };
        match project_token(&token, sm, project_root) {
            Some(FrameOrigin::Authored(location)) => {
                projection.authored = Some(location);
                break;
            }
            Some(FrameOrigin::Internal(location)) if projection.internal.is_none() => {
                projection.internal = Some(location);
            }
            _ => {}
        }
    }
    projection
}

#[derive(Debug, Default)]
struct Projection {
    authored: Option<String>,
    internal: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum FrameOrigin {
    Authored(String),
    Internal(String),
}

/// Staging-directory name prefixes the bundler mirrors project sources
/// under; a map source inside one is a copy, never the authored file.
const BUNDLER_STAGING_PREFIXES: [&str; 2] = [
    crate::bundler::SHADOW_SESSION_PREFIX,
    crate::bundler::BUNDLER_TEMPDIR_PREFIX,
];

/// Classify a mapped token and format it as `"<label>:line:col"`.
fn project_token(
    token: &sourcemap::Token<'_>,
    sm: &LoadedSourceMap,
    project_root: &Path,
) -> Option<FrameOrigin> {
    let source = token.get_source()?;
    let suffix = format!(
        ":{line}:{col}",
        line = token.get_src_line() + 1,
        col = token.get_src_col() + 1,
    );
    // Without a project root there is nothing to verify against; keep the
    // map's own label.
    if project_root.as_os_str().is_empty() {
        return Some(FrameOrigin::Authored(format!("{source}{suffix}")));
    }
    let content = token.get_source_view().map(|view| view.source());
    let path = normalize_path_lexical(&sm.dir.join(source));
    Some(match classify_path(&path, content, project_root) {
        FrameOrigin::Authored(label) => FrameOrigin::Authored(format!("{label}{suffix}")),
        FrameOrigin::Internal(label) => FrameOrigin::Internal(format!("{label}{suffix}")),
    })
}

fn absolute_path(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Decide whether `path` (absolute, lexically normalized) is an authored
/// project file. Staged copies are traced back to the project file they
/// mirror, and accepted only when the project file still holds the content
/// the map was built from.
fn classify_path(path: &Path, content: Option<&str>, project_root: &Path) -> FrameOrigin {
    let parts: Vec<_> = path.components().collect();
    let tail = |index: usize| path_to_posix_string(&parts[index + 1..].iter().collect::<PathBuf>());
    if let Some(index) = parts
        .iter()
        .rposition(|part| part.as_os_str() == "node_modules")
    {
        return FrameOrigin::Internal(format!("node_modules/{}", tail(index)));
    }
    let staging = parts.iter().rposition(|part| {
        part.as_os_str()
            .to_str()
            .is_some_and(|name| BUNDLER_STAGING_PREFIXES.iter().any(|p| name.starts_with(p)))
    });
    if let Some(index) = staging {
        let staged: PathBuf = parts[index + 1..].iter().collect();
        // The project mirror sits at the project's workspace-relative
        // subpath inside the staging root, so try each suffix.
        let mirrored = (0..staged.components().count())
            .map(|skip| staged.components().skip(skip).collect::<PathBuf>())
            .find(|rel| verified_project_file(rel, content, project_root));
        return match mirrored {
            Some(rel) => FrameOrigin::Authored(path_to_posix_string(&rel)),
            None => FrameOrigin::Internal(format!("<generated>/{}", tail(index))),
        };
    }
    let root = normalize_path_lexical(&absolute_path(project_root));
    match path.strip_prefix(&root) {
        Ok(rel) if verified_project_file(rel, content, project_root) => {
            FrameOrigin::Authored(path_to_posix_string(rel))
        }
        _ => FrameOrigin::Internal(format!(
            "external/{}",
            path.file_name().unwrap_or_default().to_string_lossy()
        )),
    }
}

fn verified_project_file(rel: &Path, content: Option<&str>, project_root: &Path) -> bool {
    let file = project_root.join(rel);
    match content {
        Some(content) => fs::read_to_string(&file).is_ok_and(|actual| actual == content),
        None => file.is_file(),
    }
}

#[derive(Debug)]
struct FrameCandidate {
    line: u32,
    col: u32,
    /// The path/URL text immediately preceding `:LINE:COL` — e.g.
    /// `"bundle.mjs"` or `"file:///zfb/bundle.mjs"`. Used by
    /// [`reproject_first_frame`] to reject frames that don't belong to
    /// the inner bundle (see [`specifier_basename`]).
    specifier: String,
}

/// Naive parser for `bundle.mjs:LINE:COL` substrings. Doesn't try to
/// fully parse v8 / workerd stack frames; we only need a line+col
/// hint plus the specifier text that precedes it.
fn find_frame_candidates(body: &str) -> Vec<FrameCandidate> {
    let mut out = Vec::new();
    let bytes = body.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            // Read the digit run.
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            // Expect ':'
            if i >= bytes.len() || bytes[i] != b':' {
                continue;
            }
            let mid = i + 1;
            let mut j = mid;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j == mid {
                continue;
            }
            let line: u32 = body[start..i].parse().unwrap_or(0);
            let col: u32 = body[mid..j].parse().unwrap_or(0);
            // Require the digit pair to be preceded by something that
            // looks like a path. We're strict-ish: insist on a `.mjs`
            // or `.js` immediately before. This dodges random `key:value`
            // pairs like `status: 500`.
            let prefix = &body[..start];
            let looks_like_frame = prefix.ends_with(".mjs:") || prefix.ends_with(".js:");
            if line > 0 && col > 0 && looks_like_frame {
                // The specifier ends right before the colon that
                // introduces the line number (already confirmed by
                // `looks_like_frame`); walk backward from there to the
                // start of the path/URL token.
                let spec_end = start - 1;
                let spec_start = find_specifier_start(body, spec_end);
                out.push(FrameCandidate {
                    line,
                    col,
                    specifier: body[spec_start..spec_end].to_string(),
                });
            }
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

/// Scan backward from `spec_end` (byte offset, exclusive) to find the
/// start of the path/URL token that ends there. Stops at whitespace or
/// any of the common stack-trace delimiters (`(`, `)`, `[`, `]`, quotes,
/// angle brackets) — none of which are legal path/URL characters, but
/// `:` is deliberately allowed through since `file://` specifiers embed
/// it.
fn find_specifier_start(body: &str, spec_end: usize) -> usize {
    let bytes = body.as_bytes();
    let mut k = spec_end;
    while k > 0 {
        let c = bytes[k - 1];
        if c.is_ascii_whitespace()
            || matches!(c, b'(' | b')' | b'[' | b']' | b'"' | b'\'' | b'<' | b'>')
        {
            break;
        }
        k -= 1;
    }
    k
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn loaded(map: sourcemap::SourceMap) -> LoadedSourceMap {
        LoadedSourceMap {
            map,
            dir: PathBuf::new(),
        }
    }

    /// Build a [`Backend::Stub`] from a closure that maps URL path → response.
    /// The closure signature mirrors the public [`HttpResponseLike`] shape.
    fn stub_backend(f: impl Fn(&str) -> HttpResponseLike + Send + Sync + 'static) -> Backend {
        Backend::Stub {
            handler: Arc::new(f),
        }
    }

    /// Records the [`DispatchMode`] every mode-bearing call arrives with,
    /// so the trait's fail-safe default can be asserted rather than
    /// assumed (issue #2014).
    #[derive(Default)]
    struct ModeRecordingHost {
        seen: Vec<DispatchMode>,
    }

    impl EmbeddedV8Host for ModeRecordingHost {
        fn dispatch_fetch(&mut self, _url_path: &str) -> Result<HttpResponseLike, RendererError> {
            // Reached only if a caller bypasses the mode-bearing seam
            // entirely; the tests below assert `seen`, so a silent
            // fall-through here shows up as an empty recording.
            Ok(HttpResponseLike::default())
        }

        fn dispatch_fetch_full_with_mode(
            &mut self,
            _url_path: &str,
            _method: &str,
            _headers: &BTreeMap<String, String>,
            _body: &[u8],
            mode: DispatchMode,
        ) -> Result<HttpResponseLike, RendererError> {
            self.seen.push(mode);
            Ok(HttpResponseLike::default())
        }
    }

    /// Guardrail 4 at the Rust seam: `dispatch_fetch_full` — the method
    /// the build-time dev content-trace endpoint calls — must arrive at
    /// the mode-bearing override as `BuildTime`, so no existing call
    /// site silently gains request-time capability.
    #[test]
    fn dispatch_fetch_full_delegates_as_build_time() {
        let mut host = ModeRecordingHost::default();
        host.dispatch_fetch_full("/__zfb_content_trace", "GET", &BTreeMap::new(), &[])
            .expect("dispatch");
        assert_eq!(host.seen, vec![DispatchMode::BuildTime]);
    }

    /// The one shape `ssr_adapter.rs` uses: an explicit `RequestTime`
    /// reaches the override unchanged. Paired with the test above so a
    /// seam stuck on either value fails one of the two.
    #[test]
    fn explicit_request_time_reaches_the_mode_bearing_override() {
        let mut host = ModeRecordingHost::default();
        host.dispatch_fetch_full_with_mode(
            "/api/submit",
            "POST",
            &BTreeMap::new(),
            b"payload",
            DispatchMode::RequestTime,
        )
        .expect("dispatch");
        host.dispatch_fetch_full("/about", "GET", &BTreeMap::new(), &[])
            .expect("dispatch");
        assert_eq!(
            host.seen,
            vec![DispatchMode::RequestTime, DispatchMode::BuildTime],
            "mode must be per-call, not sticky on the host"
        );
    }

    /// Build a stub response with status 200 and `text/html` content type.
    fn html_ok(body: &'static str) -> HttpResponseLike {
        HttpResponseLike {
            status: 200,
            content_type: "text/html; charset=utf-8".into(),
            body: body.as_bytes().to_vec(),
            ..Default::default()
        }
    }

    fn dummy_manifest() -> BundleManifest {
        BundleManifest {
            bundle_basename: "bundle.mjs".into(),
            routes: vec![],
        }
    }

    #[test]
    fn render_all_partitions_ssg_vs_ssr_and_writes_files() {
        let backend = stub_backend(|path| match path {
            "/" => HttpResponseLike {
                status: 200,
                content_type: "text/html; charset=utf-8".into(),
                body: b"<html><body><h1>Home</h1></body></html>".to_vec(),
                ..Default::default()
            },
            "/about" => HttpResponseLike {
                status: 200,
                content_type: "text/html; charset=utf-8".into(),
                body: b"<html><body>About</body></html>".to_vec(),
                ..Default::default()
            },
            "/feed.xml" => HttpResponseLike {
                status: 200,
                content_type: "application/xml".into(),
                body: b"<rss/>".to_vec(),
                ..Default::default()
            },
            _ => HttpResponseLike {
                status: 404,
                content_type: "text/plain".into(),
                body: b"nope".to_vec(),
                ..Default::default()
            },
        });

        let dist = tempfile::tempdir().unwrap();
        let mut prerender_map = BTreeMap::new();
        // /preview is SSR-only; the renderer must SKIP it.
        prerender_map.insert("/preview".to_string(), false);
        // / and /about default to SSG (no entry needed; absent → true).
        // /feed.xml: explicit true.
        prerender_map.insert("/feed.xml".to_string(), true);

        let universe = vec![
            RouteUniverseEntry {
                url_path: "/".into(),
                output_path: PathBuf::from("index.html"),
                route_key: "/".into(),
                static_html: false,
                source_path: None,
            },
            RouteUniverseEntry {
                url_path: "/about".into(),
                output_path: PathBuf::from("about/index.html"),
                route_key: "/about".into(),
                static_html: false,
                source_path: None,
            },
            RouteUniverseEntry {
                url_path: "/feed.xml".into(),
                output_path: PathBuf::from("feed.xml"),
                route_key: "/feed.xml".into(),
                static_html: false,
                source_path: None,
            },
            RouteUniverseEntry {
                url_path: "/preview".into(),
                output_path: PathBuf::from("preview/index.html"),
                route_key: "/preview".into(),
                static_html: false,
                source_path: None,
            },
        ];

        let out = render_all(RendererInput {
            bundle_path: PathBuf::from("/dev/null"),
            sourcemap_path: PathBuf::from("/dev/null"),
            manifest: dummy_manifest(),
            dist_dir: dist.path().to_path_buf(),
            route_universe: universe,
            prerender_map,
            backend,
            request_timeout: None,
            prod_head_assets: None,
            project_root: PathBuf::new(),
        })
        .expect("render_all");

        // SSG side: 3 files written in input order.
        assert_eq!(out.ssg_files_written.len(), 3);
        let index = fs::read_to_string(dist.path().join("index.html")).unwrap();
        assert!(index.contains("Home"));
        // Issue #524: doctype is prepended even in dev mode (prod_head_assets
        // is None here), so the `<html>`-rooted page leaves quirks mode.
        assert!(
            index.starts_with("<!doctype html>\n<html"),
            "index.html must start with the doctype: {index:?}"
        );
        let about = fs::read_to_string(dist.path().join("about/index.html")).unwrap();
        assert!(about.contains("About"));
        assert!(about.starts_with("<!doctype html>\n<html"));
        let feed = fs::read_to_string(dist.path().join("feed.xml")).unwrap();
        assert!(feed.contains("<rss/>"));
        // Non-HTML output (`<rss/>`) must NOT be given a doctype.
        assert!(
            !feed.contains("<!doctype"),
            "feed.xml must not be given a doctype: {feed:?}"
        );
        // Sentinel: zero pages contain the v0 stub string.
        for p in &out.ssg_files_written {
            let body = fs::read_to_string(p).unwrap();
            assert!(
                !body.contains("<h1>zfb build (v1 stub)</h1>"),
                "v0 stub leaked into {}",
                p.display()
            );
        }
        // SSR side: only /preview.
        assert_eq!(out.ssr_manifest.routes.len(), 1);
        assert_eq!(out.ssr_manifest.routes[0].url_path, "/preview");
    }

    #[test]
    fn missing_prerender_entry_defaults_to_ssg() {
        let dist = tempfile::tempdir().unwrap();
        let universe = vec![RouteUniverseEntry {
            url_path: "/".into(),
            output_path: PathBuf::from("index.html"),
            route_key: "/".into(),
            static_html: false,
            source_path: None,
        }];
        let out = render_all(RendererInput {
            bundle_path: PathBuf::from("/dev/null"),
            sourcemap_path: PathBuf::from("/dev/null"),
            manifest: dummy_manifest(),
            dist_dir: dist.path().to_path_buf(),
            route_universe: universe,
            prerender_map: BTreeMap::new(),
            backend: stub_backend(|_| html_ok("<html>ok</html>")),
            request_timeout: None,
            prod_head_assets: None,
            project_root: PathBuf::new(),
        })
        .unwrap();
        assert_eq!(out.ssg_files_written.len(), 1);
        assert!(out.ssr_manifest.routes.is_empty());
    }

    #[test]
    fn non_2xx_response_surfaces_render_failed_with_body() {
        let dist = tempfile::tempdir().unwrap();
        let universe = vec![RouteUniverseEntry {
            url_path: "/error".into(),
            output_path: PathBuf::from("error/index.html"),
            route_key: "/error".into(),
            static_html: false,
            source_path: None,
        }];
        let err = render_all(RendererInput {
            bundle_path: PathBuf::from("/dev/null"),
            sourcemap_path: PathBuf::from("/dev/null"),
            manifest: dummy_manifest(),
            dist_dir: dist.path().to_path_buf(),
            route_universe: universe,
            prerender_map: BTreeMap::new(),
            backend: stub_backend(|_| HttpResponseLike {
                status: 500,
                content_type: "text/plain".into(),
                body: b"Error: boom\n  at fetch (bundle.mjs:42:7)\n".to_vec(),
                ..Default::default()
            }),
            request_timeout: None,
            prod_head_assets: None,
            project_root: PathBuf::new(),
        })
        .unwrap_err();
        match err {
            RendererError::RenderFailed { status, body, .. } => {
                assert_eq!(status, 500);
                assert!(body.contains("Error: boom"));
            }
            other => unreachable!("expected RenderFailed, got {other:?}"),
        }
    }

    /// Console-log surfacing for the embedded V8 backend (issue #700).
    ///
    /// The bug fixed here: `EmbeddedV8Guard::collect_logs` hard-coded
    /// `String::new()`, so the render-failure log-surfacing path in
    /// [`render_all`] never fired for the production backend. These
    /// tests pin the wiring with an in-process `EmbeddedV8Host` double
    /// — the real console capture inside the V8 isolate is covered by
    /// `zfb-render/tests/direct_v8_console_logs.rs`.
    #[cfg(feature = "direct-v8")]
    mod embedded_v8_console_logs {
        use super::*;
        use std::sync::atomic::{AtomicBool, Ordering};

        /// Minimal `EmbeddedV8Host` double: serves a canned response
        /// (or a dispatch error) and reports canned console logs via
        /// `drain_console_logs`, recording that the drain happened.
        struct LoggingHost {
            /// `None` → every dispatch fails (render-failure path).
            response: Option<HttpResponseLike>,
            logs: String,
            drained: Arc<AtomicBool>,
        }

        impl EmbeddedV8Host for LoggingHost {
            fn dispatch_fetch(
                &mut self,
                _url_path: &str,
            ) -> Result<HttpResponseLike, RendererError> {
                match &self.response {
                    Some(resp) => Ok(resp.clone()),
                    None => Err(RendererError::EmbeddedV8("isolate exploded".into())),
                }
            }

            fn drain_console_logs(&mut self) -> String {
                self.drained.store(true, Ordering::SeqCst);
                std::mem::take(&mut self.logs)
            }
        }

        fn embedded_backend(
            response: Option<HttpResponseLike>,
            logs: &str,
            drained: Arc<AtomicBool>,
        ) -> Backend {
            let logs = logs.to_string();
            Backend::EmbeddedV8 {
                host_factory: Arc::new(move |_bundle_path| {
                    Ok(Box::new(LoggingHost {
                        response: response.clone(),
                        logs: logs.clone(),
                        drained: drained.clone(),
                    }))
                }),
            }
        }

        fn single_route_universe() -> Vec<RouteUniverseEntry> {
            vec![RouteUniverseEntry {
                url_path: "/".into(),
                output_path: PathBuf::from("index.html"),
                route_key: "/".into(),
                static_html: false,
                source_path: None,
            }]
        }

        fn renderer_input(backend: Backend, dist_dir: PathBuf) -> RendererInput {
            RendererInput {
                bundle_path: PathBuf::from("/dev/null"),
                sourcemap_path: PathBuf::from("/dev/null"),
                manifest: dummy_manifest(),
                dist_dir,
                route_universe: single_route_universe(),
                prerender_map: BTreeMap::new(),
                backend,
                request_timeout: None,
                prod_head_assets: None,
                project_root: PathBuf::new(),
            }
        }

        #[test]
        fn render_failure_drains_embedded_host_console_logs() {
            let drained = Arc::new(AtomicBool::new(false));
            let backend =
                embedded_backend(None, "[error] worker exploded mid-render", drained.clone());
            let dist = tempfile::tempdir().unwrap();
            let err = render_all(renderer_input(backend, dist.path().to_path_buf()))
                .expect_err("dispatch failure must fail the render");
            assert!(
                matches!(err, RendererError::EmbeddedV8(_)),
                "expected EmbeddedV8 error, got {err:?}"
            );
            assert!(
                drained.load(Ordering::SeqCst),
                "render_all must drain the embedded host's console logs on \
                 the failure path (issue #700: this path never fired because \
                 collect_logs hard-coded an empty string)"
            );
        }

        #[test]
        fn dev_mode_render_one_drains_console_logs_each_render() {
            let drained = Arc::new(AtomicBool::new(false));
            let backend = embedded_backend(None, "[log] stale line", drained.clone());
            let mut state = start(RendererStartInput {
                bundle_path: PathBuf::from("/dev/null"),
                sourcemap_path: PathBuf::from("/dev/null"),
                backend,
                request_timeout: None,
            })
            .expect("start");
            let dist = tempfile::tempdir().unwrap();
            let entry = single_route_universe().remove(0);
            render_one(&mut state, &entry, dist.path(), Path::new(""))
                .expect_err("dispatch failure must fail the render");
            assert!(
                drained.load(Ordering::SeqCst),
                "render_one must drain the console buffer so a long-lived \
                 dev session does not pin stale logs at the cap"
            );
        }

        #[test]
        fn green_render_surfaces_embedded_host_console_logs_as_runtime_logs() {
            let drained = Arc::new(AtomicBool::new(false));
            let backend = embedded_backend(
                Some(html_ok("<html><body>ok</body></html>")),
                "[log] hello from worker\n[warn] deprecation notice",
                drained.clone(),
            );
            let dist = tempfile::tempdir().unwrap();
            let out =
                render_all(renderer_input(backend, dist.path().to_path_buf())).expect("render_all");
            assert!(drained.load(Ordering::SeqCst));
            assert_eq!(
                out.runtime_logs, "[log] hello from worker\n[warn] deprecation notice",
                "drained console logs must reach RendererOutput::runtime_logs"
            );
        }
    }

    #[test]
    fn render_all_without_prod_head_assets_writes_html_byte_for_byte() {
        // Dev-no-regression assertion: when `prod_head_assets` is None,
        // the renderer must write the worker's HTML response to disk
        // unchanged. A future regression that inadvertently always
        // injects (e.g. a default-Some) would trip this.
        let raw_html = b"<!doctype html><html><head><title>T</title></head><body>x</body></html>";
        let raw_html_owned = raw_html.to_vec();
        let dist = tempfile::tempdir().unwrap();
        let universe = vec![RouteUniverseEntry {
            url_path: "/".into(),
            output_path: PathBuf::from("index.html"),
            route_key: "/".into(),
            static_html: false,
            source_path: None,
        }];
        render_all(RendererInput {
            bundle_path: PathBuf::from("/dev/null"),
            sourcemap_path: PathBuf::from("/dev/null"),
            manifest: dummy_manifest(),
            dist_dir: dist.path().to_path_buf(),
            route_universe: universe,
            prerender_map: BTreeMap::new(),
            backend: Backend::Stub {
                handler: Arc::new(move |_| HttpResponseLike {
                    status: 200,
                    content_type: "text/html; charset=utf-8".into(),
                    body: raw_html_owned.clone(),
                    ..Default::default()
                }),
            },
            request_timeout: None,
            prod_head_assets: None,
            project_root: PathBuf::new(),
        })
        .expect("render_all");
        let written = fs::read(dist.path().join("index.html")).unwrap();
        assert_eq!(written, raw_html);
    }

    #[test]
    fn render_all_with_prod_head_assets_injects_link_and_script() {
        let raw_html = b"<!doctype html><html><head><title>T</title></head><body>x</body></html>";
        let raw_html_owned = raw_html.to_vec();
        let dist = tempfile::tempdir().unwrap();
        let universe = vec![RouteUniverseEntry {
            url_path: "/".into(),
            output_path: PathBuf::from("index.html"),
            route_key: "/".into(),
            static_html: false,
            source_path: None,
        }];
        let assets = crate::head_inject::ProdHeadAssets {
            css_url: Some("/assets/styles.css".into()),
            island_module_urls: vec!["/assets/islands.js".into()],
        };
        render_all(RendererInput {
            bundle_path: PathBuf::from("/dev/null"),
            sourcemap_path: PathBuf::from("/dev/null"),
            manifest: dummy_manifest(),
            dist_dir: dist.path().to_path_buf(),
            route_universe: universe,
            prerender_map: BTreeMap::new(),
            backend: Backend::Stub {
                handler: Arc::new(move |_| HttpResponseLike {
                    status: 200,
                    content_type: "text/html; charset=utf-8".into(),
                    body: raw_html_owned.clone(),
                    ..Default::default()
                }),
            },
            request_timeout: None,
            prod_head_assets: Some(assets),
            project_root: PathBuf::new(),
        })
        .expect("render_all");
        let written = fs::read_to_string(dist.path().join("index.html")).unwrap();
        let close_at = written.find("</head>").unwrap();
        let link_at = written.find("<link rel=\"stylesheet\"").unwrap();
        let script_at = written.find("src=\"/assets/islands.js\"").unwrap();
        assert!(link_at < close_at);
        assert!(script_at < close_at);
        assert!(written.contains("<title>T</title>"));
        assert!(written.contains("<body>x</body>"));
    }

    #[test]
    fn render_all_prod_prepends_doctype_when_body_lacks_one() {
        // Issue #524: a doctype-less `<html>` body in prod mode must get
        // BOTH the head-asset injection AND the doctype prefix.
        let raw_html = b"<html lang=\"en\"><head><title>T</title></head><body>x</body></html>";
        let raw_html_owned = raw_html.to_vec();
        let dist = tempfile::tempdir().unwrap();
        let universe = vec![RouteUniverseEntry {
            url_path: "/".into(),
            output_path: PathBuf::from("index.html"),
            route_key: "/".into(),
            static_html: false,
            source_path: None,
        }];
        let assets = crate::head_inject::ProdHeadAssets {
            css_url: Some("/assets/styles.css".into()),
            island_module_urls: vec![],
        };
        render_all(RendererInput {
            bundle_path: PathBuf::from("/dev/null"),
            sourcemap_path: PathBuf::from("/dev/null"),
            manifest: dummy_manifest(),
            dist_dir: dist.path().to_path_buf(),
            route_universe: universe,
            prerender_map: BTreeMap::new(),
            backend: Backend::Stub {
                handler: Arc::new(move |_| HttpResponseLike {
                    status: 200,
                    content_type: "text/html; charset=utf-8".into(),
                    body: raw_html_owned.clone(),
                    ..Default::default()
                }),
            },
            request_timeout: None,
            prod_head_assets: Some(assets),
            project_root: PathBuf::new(),
        })
        .expect("render_all");
        let written = fs::read_to_string(dist.path().join("index.html")).unwrap();
        assert!(
            written.starts_with("<!doctype html>\n<html"),
            "prod output must start with the doctype: {written:?}"
        );
        // The head-asset injection still ran on the same document.
        assert!(written.contains("<link rel=\"stylesheet\" href=\"/assets/styles.css\">"));
        // No double doctype.
        assert_eq!(written.matches("<!doctype").count(), 1);
    }

    #[test]
    fn render_all_passes_through_non_html_routes_when_assets_present() {
        // `feed.xml` carries no `</head>` — head_inject must passthrough
        // even when `prod_head_assets` is Some. Critical: the route
        // universe in real builds mixes HTML and non-HTML outputs.
        let xml_body = b"<?xml version=\"1.0\"?><rss/>";
        let xml_owned = xml_body.to_vec();
        let dist = tempfile::tempdir().unwrap();
        let universe = vec![RouteUniverseEntry {
            url_path: "/feed.xml".into(),
            output_path: PathBuf::from("feed.xml"),
            route_key: "/feed.xml".into(),
            static_html: false,
            source_path: None,
        }];
        let assets = crate::head_inject::ProdHeadAssets {
            css_url: Some("/assets/styles.css".into()),
            island_module_urls: vec![],
        };
        render_all(RendererInput {
            bundle_path: PathBuf::from("/dev/null"),
            sourcemap_path: PathBuf::from("/dev/null"),
            manifest: dummy_manifest(),
            dist_dir: dist.path().to_path_buf(),
            route_universe: universe,
            prerender_map: BTreeMap::new(),
            backend: Backend::Stub {
                handler: Arc::new(move |_| HttpResponseLike {
                    status: 200,
                    content_type: "application/xml".into(),
                    body: xml_owned.clone(),
                    ..Default::default()
                }),
            },
            request_timeout: None,
            prod_head_assets: Some(assets),
            project_root: PathBuf::new(),
        })
        .expect("render_all");
        let written = fs::read(dist.path().join("feed.xml")).unwrap();
        assert_eq!(written, xml_body);
    }

    /// perf-3: `render_all` reads the map only when a page fails. A missing,
    /// unreadable or corrupt map must give what the eager read gave: no map.
    #[test]
    fn deferred_sourcemap_reads_on_first_use_and_matches_the_eager_read() {
        let dir = tempfile::tempdir().unwrap();
        let mut builder = sourcemap::SourceMapBuilder::new(None);
        let src = builder.add_source("pages/error.tsx");
        builder.add_raw(0, 0, 4, 2, Some(src), None, false);
        let good = dir.path().join("good.mjs.map");
        builder
            .into_sourcemap()
            .to_writer(fs::File::create(&good).unwrap())
            .unwrap();
        let corrupt = dir.path().join("corrupt.mjs.map");
        fs::write(&corrupt, "{ not a map").unwrap();
        let missing = dir.path().join("missing.mjs.map");

        let lazy = LazySourceMap::deferred(good.clone());
        assert!(lazy.map.get().is_none(), "nothing is read up front");
        let body = "TypeError: boom\n  at fetch (good.mjs:1:1)\n";
        let projected = reproject_first_frame(body, lazy.get().unwrap(), "good.mjs", Path::new(""))
            .authored
            .expect("reprojection through the deferred map");
        assert!(
            projected.starts_with("pages/error.tsx:5:"),
            "got {projected}"
        );

        for path in [corrupt, missing] {
            assert!(load_sourcemap(&path).is_none());
            assert!(LazySourceMap::deferred(path.clone()).get().is_none());
            assert!(LazySourceMap::eager(path).get().is_none());
        }
    }

    #[test]
    fn sourcemap_reprojection_finds_user_file() {
        // Hand-roll a sourcemap that maps bundle line 1 col 1 → src
        // pages/error.tsx line 5 col 3. The simplest way to do this
        // robustly across `sourcemap` crate versions is to use its
        // builder API.
        let mut builder = sourcemap::SourceMapBuilder::new(None);
        let src_id = builder.add_source("pages/error.tsx");
        builder.set_source_contents(
            src_id,
            Some("export function boom() { throw new Error('x'); }"),
        );
        // dst (generated) line 0 col 0 maps to src (original) line 4
        // col 2 (both 0-based in the builder). That corresponds to
        // user-visible line 5 col 3.
        builder.add_raw(0, 0, 4, 2, Some(src_id), None, false);
        let sm = builder.into_sourcemap();

        // Body that mentions the bundle frame.
        let body = "TypeError: boom\n  at fetch (bundle.mjs:1:1)\n";
        let projected = reproject_first_frame(body, &loaded(sm), "bundle.mjs", Path::new(""))
            .authored
            .expect("reprojection");
        assert!(
            projected.starts_with("pages/error.tsx:5:"),
            "got {projected}"
        );
    }

    /// #1714: the dev content-trace wrapper is a separately-numbered ESM
    /// module (`file:///zfb/__zfb_dev_content_trace_wrapper.mjs`, epic
    /// #1712) loaded alongside the inner bundle. A wrapper-thrown error's
    /// small `line:col` must not be mis-reprojected against the inner
    /// bundle's sourcemap. The sourcemap here deliberately CAN resolve the
    /// wrapper's coordinates (to a bogus source) — proving `None` comes
    /// from specifier filtering, not from a plain lookup miss.
    #[test]
    fn reproject_first_frame_ignores_wrapper_only_frame() {
        let mut builder = sourcemap::SourceMapBuilder::new(None);
        let trap_id = builder.add_source("pages/should-not-resolve.tsx");
        builder.set_source_contents(trap_id, Some("// trap"));
        builder.add_raw(0, 0, 0, 0, Some(trap_id), None, false);
        let sm = builder.into_sourcemap();

        let body =
            "TypeError: boom\n  at wrap (file:///zfb/__zfb_dev_content_trace_wrapper.mjs:1:1)\n";
        let projected =
            reproject_first_frame(body, &loaded(sm), "bundle.mjs", Path::new("")).authored;
        assert!(
            projected.is_none(),
            "wrapper-only frame must not be mis-reprojected, got {projected:?}"
        );
    }

    /// #1714: a wrapper frame followed by a genuine inner-bundle frame —
    /// the wrapper frame is skipped and the inner-bundle frame reprojects.
    #[test]
    fn reproject_first_frame_skips_wrapper_frame_and_resolves_inner_bundle_frame() {
        let mut builder = sourcemap::SourceMapBuilder::new(None);
        let trap_id = builder.add_source("pages/should-not-resolve.tsx");
        builder.set_source_contents(trap_id, Some("// trap"));
        builder.add_raw(0, 0, 0, 0, Some(trap_id), None, false);
        let foo_id = builder.add_source("pages/foo.tsx");
        builder.set_source_contents(foo_id, Some("// foo"));
        // dst (bundle) line 10 col 5 (1-based) -> src pages/foo.tsx line 10
        // col 5.
        builder.add_raw(9, 4, 9, 4, Some(foo_id), None, false);
        let sm = builder.into_sourcemap();

        let body = "TypeError: boom\n  at wrap (file:///zfb/__zfb_dev_content_trace_wrapper.mjs:1:1)\n  at fetch (bundle.mjs:10:5)\n";
        let projected = reproject_first_frame(body, &loaded(sm), "bundle.mjs", Path::new(""))
            .authored
            .expect("inner-bundle frame should reproject");
        assert!(
            projected.starts_with("pages/foo.tsx:10:"),
            "expected pages/foo.tsx:10:*, got {projected}"
        );
    }

    /// #1714 (codex review follow-up): `zfb_render::embedded_v8::synthesise_specifier`
    /// percent-encodes bytes outside its safe set (e.g. a space) when it
    /// turns the raw bundle basename into a `file:///zfb/…` V8 specifier —
    /// a bundle named `"bundle #1.mjs"` is printed back as
    /// `"bundle%20%231.mjs"`. The basename comparison must decode that
    /// before matching against `expected_inner_bundle_basename`, which is
    /// always the raw filesystem name.
    #[test]
    fn reproject_first_frame_matches_percent_encoded_specifier() {
        let mut builder = sourcemap::SourceMapBuilder::new(None);
        let foo_id = builder.add_source("pages/foo.tsx");
        builder.set_source_contents(foo_id, Some("// foo"));
        builder.add_raw(0, 0, 4, 2, Some(foo_id), None, false);
        let sm = builder.into_sourcemap();

        let body = "TypeError: boom\n  at fetch (file:///zfb/bundle%20%231.mjs:1:1)\n";
        let projected = reproject_first_frame(body, &loaded(sm), "bundle #1.mjs", Path::new(""))
            .authored
            .expect("percent-encoded specifier should still match the raw basename");
        assert!(projected.starts_with("pages/foo.tsx:5:"), "got {projected}");
    }

    #[test]
    fn sourcemap_missing_file_does_not_panic() {
        let sm = load_sourcemap(Path::new("/no/such/path"));
        assert!(sm.is_none());
    }

    #[test]
    fn join_url_handles_trailing_and_leading_slashes() {
        assert_eq!(
            join_url("http://127.0.0.1:1234/", "/about"),
            "http://127.0.0.1:1234/about"
        );
        assert_eq!(
            join_url("http://127.0.0.1:1234", "/about"),
            "http://127.0.0.1:1234/about"
        );
        assert_eq!(
            join_url("http://127.0.0.1:1234/", "about"),
            "http://127.0.0.1:1234/about"
        );
    }

    #[test]
    fn render_all_includes_user_location_when_bundle_throws() {
        // Compose a sourcemap on disk that maps bundle line 1 col 1
        // to pages/error.tsx line 5 col 3.
        let tmp = tempfile::tempdir().unwrap();
        let bundle_path = tmp.path().join("bundle.mjs");
        let map_path = tmp.path().join("bundle.mjs.map");
        fs::write(&bundle_path, "// not loaded by this test\n").unwrap();

        let mut builder = sourcemap::SourceMapBuilder::new(None);
        let src_id = builder.add_source("pages/error.tsx");
        builder.set_source_contents(
            src_id,
            Some("export function boom() { throw new Error('x'); }"),
        );
        builder.add_raw(0, 0, 4, 2, Some(src_id), None, false);
        let mut buf = Vec::new();
        builder.into_sourcemap().to_writer(&mut buf).unwrap();
        fs::write(&map_path, &buf).unwrap();

        // Backend::Stub simulates a bundle-thrown error with a stack frame
        // pointing at bundle.mjs:1:1. This is the key acceptance criterion
        // for this sub: renderer logic stays testable without booting a real
        // V8 isolate.
        let dist = tempfile::tempdir().unwrap();
        let universe = vec![RouteUniverseEntry {
            url_path: "/".into(),
            output_path: PathBuf::from("index.html"),
            route_key: "/".into(),
            static_html: false,
            source_path: None,
        }];

        let err = render_all(RendererInput {
            bundle_path,
            sourcemap_path: map_path,
            manifest: dummy_manifest(),
            dist_dir: dist.path().to_path_buf(),
            route_universe: universe,
            prerender_map: BTreeMap::new(),
            backend: stub_backend(|_| HttpResponseLike {
                status: 500,
                content_type: "text/plain".into(),
                body: b"Error: explode\n  at fetch (bundle.mjs:1:1)\n".to_vec(),
                ..Default::default()
            }),
            request_timeout: None,
            prod_head_assets: None,
            project_root: PathBuf::new(),
        })
        .unwrap_err();

        match err {
            RendererError::RenderFailed {
                user_location,
                body,
                ..
            } => {
                let loc = user_location.expect("expected user_location to be projected");
                assert!(
                    loc.starts_with("pages/error.tsx:5:"),
                    "expected pages/error.tsx:5:* got {loc}; body={body}"
                );
            }
            other => unreachable!("expected RenderFailed, got {other:?}"),
        }
    }

    /// Key acceptance criterion from the spec: `Backend::Stub` simulates a
    /// non-2xx response carrying a `bundle.mjs:line:col` frame and the
    /// renderer asserts `user_location: Some("pages/foo.tsx:42:10")`
    /// re-projection. Tests renderer logic end-to-end without V8.
    #[test]
    fn stub_backend_sourcemap_reprojection_user_location() {
        let tmp = tempfile::tempdir().unwrap();
        let map_path = tmp.path().join("bundle.mjs.map");

        // Map bundle line 42 col 10 → pages/foo.tsx line 42 col 10.
        // (Builder uses 0-based; user-visible is 1-based.)
        let mut builder = sourcemap::SourceMapBuilder::new(None);
        let src_id = builder.add_source("pages/foo.tsx");
        builder.set_source_contents(src_id, Some("// foo"));
        // bundle dst line 41 col 9 (0-based) → pages/foo.tsx line 41 col 9
        builder.add_raw(41, 9, 41, 9, Some(src_id), None, false);
        let mut buf = Vec::new();
        builder.into_sourcemap().to_writer(&mut buf).unwrap();
        fs::write(&map_path, &buf).unwrap();

        let dist = tempfile::tempdir().unwrap();
        let universe = vec![RouteUniverseEntry {
            url_path: "/foo".into(),
            output_path: PathBuf::from("foo/index.html"),
            route_key: "/foo".into(),
            static_html: false,
            source_path: None,
        }];

        let err = render_all(RendererInput {
            // The basename here must match the `bundle.mjs:42:10` frame in
            // the stub response below — reprojection now filters frames by
            // the inner-bundle basename derived from `bundle_path` (#1714).
            bundle_path: PathBuf::from("bundle.mjs"),
            sourcemap_path: map_path,
            manifest: dummy_manifest(),
            dist_dir: dist.path().to_path_buf(),
            route_universe: universe,
            prerender_map: BTreeMap::new(),
            backend: stub_backend(|_| HttpResponseLike {
                status: 500,
                content_type: "text/plain".into(),
                body: b"RenderError: oops\n  at render (bundle.mjs:42:10)\n".to_vec(),
                ..Default::default()
            }),
            request_timeout: None,
            prod_head_assets: None,
            project_root: PathBuf::new(),
        })
        .unwrap_err();

        match err {
            RendererError::RenderFailed { user_location, .. } => {
                let loc = user_location.expect("user_location must be set");
                assert!(
                    loc.starts_with("pages/foo.tsx:42:"),
                    "expected pages/foo.tsx:42:* got {loc}"
                );
            }
            other => unreachable!("expected RenderFailed, got {other:?}"),
        }
    }

    #[test]
    fn reload_swaps_renderer_state_via_stub_backend() {
        // Reload semantics: destroy old backend, construct new one.
        // Under Backend::Stub this is zero-cost (no subprocess) but
        // confirms the sequence: start → reload → render_one → shutdown.
        let tmp = tempfile::tempdir().unwrap();
        let bundle_path = tmp.path().join("bundle.mjs");
        fs::write(&bundle_path, "// dev bundle\n").unwrap();
        let map_path = tmp.path().join("bundle.mjs.map");

        let state = start(RendererStartInput {
            bundle_path: bundle_path.clone(),
            sourcemap_path: map_path.clone(),
            backend: stub_backend(|_| html_ok("<p>before</p>")),
            request_timeout: None,
        })
        .expect("initial start");

        // The reload consumes the previous state and returns a fresh one.
        // We then drive render_one against the new state to confirm it's
        // wired up to the (different) stub.
        let mut reloaded = reload(
            state,
            RendererStartInput {
                bundle_path,
                sourcemap_path: map_path,
                backend: stub_backend(|_| html_ok("<p>after</p>")),
                request_timeout: None,
            },
        )
        .expect("reload");

        let dist = tempfile::tempdir().unwrap();
        let entry = RouteUniverseEntry {
            url_path: "/".into(),
            output_path: PathBuf::from("index.html"),
            route_key: "/".into(),
            static_html: false,
            source_path: None,
        };
        let written =
            render_one(&mut reloaded, &entry, dist.path(), dist.path()).expect("render_one");
        let body = fs::read_to_string(written).unwrap();
        assert!(body.contains("after"), "expected 'after' body, got: {body}");

        // Idempotent shutdown still works after reload.
        shutdown(reloaded).expect("shutdown");
    }

    #[test]
    fn frame_candidate_parser_only_matches_path_lookalikes() {
        let body = "status: 500, at file (bundle.mjs:42:7), random 1:2 noise";
        let cands = find_frame_candidates(body);
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].line, 42);
        assert_eq!(cands[0].col, 7);
        // `find_specifier_start` walks back from the pre-`:` byte to the `(`
        // delimiter, capturing only the bare filename token.
        assert_eq!(cands[0].specifier, "bundle.mjs");

        // A full `file://` specifier: `find_specifier_start` must let the
        // scheme's own `:` bytes through (they are not delimiters) and stop at
        // the `(`, capturing the whole URL — this is the specifier text the
        // basename filter later compares against.
        let url_body = "TypeError: boom\n  at fetch (file:///zfb/bundle.mjs:10:5)\n";
        let url_cands = find_frame_candidates(url_body);
        assert_eq!(url_cands.len(), 1);
        assert_eq!(url_cands[0].line, 10);
        assert_eq!(url_cands[0].col, 5);
        assert_eq!(url_cands[0].specifier, "file:///zfb/bundle.mjs");
    }

    // ---- strip_static_html_frontmatter (Sub 409) ---------------------------

    #[test]
    fn strip_frontmatter_no_frontmatter() {
        let input = "<!doctype html><html></html>";
        assert_eq!(strip_static_html_frontmatter(input), input);
    }

    #[test]
    fn strip_frontmatter_strips_yaml_block() {
        let input = "---\ntitle: Hello\n---\n<!doctype html><html></html>";
        assert_eq!(
            strip_static_html_frontmatter(input),
            "<!doctype html><html></html>"
        );
    }

    #[test]
    fn strip_frontmatter_handles_crlf() {
        let input = "---\r\ntitle: Hello\r\n---\r\n<!doctype html>";
        assert_eq!(strip_static_html_frontmatter(input), "<!doctype html>");
    }

    #[test]
    fn strip_frontmatter_no_closing_marker_returns_original() {
        let input = "---\ntitle: Hello\n<!doctype html>";
        // No closing `---` — return the full input unchanged.
        assert_eq!(strip_static_html_frontmatter(input), input);
    }

    #[test]
    fn strip_frontmatter_empty_body_after_close() {
        let input = "---\ntitle: Hi\n---\n";
        assert_eq!(strip_static_html_frontmatter(input), "");
    }

    #[test]
    fn strip_frontmatter_strips_bom() {
        // BOM + frontmatter: body starts after `---\n`.
        let input = "\u{feff}---\ntitle: Hi\n---\n<html/>";
        assert_eq!(strip_static_html_frontmatter(input), "<html/>");
    }

    #[test]
    fn strip_frontmatter_non_ascii_after_dashes_does_not_panic() {
        // Regression: a `---é` line (three dashes immediately followed by a
        // multibyte char) used to slice mid-UTF-8 and panic. It is not a
        // valid closing marker, so the full input is returned unchanged.
        let input = "---\n\n---é more";
        assert_eq!(strip_static_html_frontmatter(input), input);
    }

    #[test]
    fn strip_frontmatter_skips_non_ascii_dashes_then_finds_real_close() {
        // A `---é` line is skipped; the later real `---` line closes the block.
        let input = "---\n---é\n---\nBODY";
        assert_eq!(strip_static_html_frontmatter(input), "BODY");
    }

    // ---- static HTML bypass in render_all (Sub 409) -----------------------

    #[test]
    fn static_html_route_written_verbatim_backend_never_called() {
        // The stub backend panics if called. If the static-HTML bypass
        // is wired correctly, the panic never fires.
        let project_root = tempfile::tempdir().unwrap();
        let dist = tempfile::tempdir().unwrap();

        // Write the source `.html` file into the project root.
        let pages_dir = project_root.path().join("pages");
        fs::create_dir_all(&pages_dir).unwrap();
        let src = pages_dir.join("about.html");
        fs::write(
            &src,
            "---\ntitle: About\n---\n<!doctype html><html><body>About</body></html>",
        )
        .unwrap();

        let universe = vec![RouteUniverseEntry {
            url_path: "/about".into(),
            output_path: PathBuf::from("about/index.html"),
            route_key: "/about".into(),
            static_html: true,
            source_path: Some(PathBuf::from("pages/about.html")),
        }];

        // The stub backend panics. This proves it is never called.
        let backend = Backend::Stub {
            handler: Arc::new(|_| panic!("backend must not be called for static-HTML routes")),
        };

        let out = render_all(RendererInput {
            bundle_path: PathBuf::from("/dev/null"),
            sourcemap_path: PathBuf::from("/dev/null"),
            manifest: dummy_manifest(),
            dist_dir: dist.path().to_path_buf(),
            project_root: project_root.path().to_path_buf(),
            route_universe: universe,
            prerender_map: BTreeMap::new(),
            backend,
            request_timeout: None,
            prod_head_assets: None,
        })
        .expect("render_all should succeed for static-HTML route");

        assert_eq!(out.ssg_files_written.len(), 1);

        let written = fs::read_to_string(dist.path().join("about/index.html")).unwrap();
        // Frontmatter should be stripped; body should be verbatim.
        assert!(
            !written.contains("title: About"),
            "frontmatter must be stripped"
        );
        assert!(
            written.contains("<!doctype html>"),
            "body must start with <!doctype html>"
        );
        assert!(written.contains("About"), "body content must be preserved");
    }

    #[test]
    fn static_html_route_index_page_verbatim() {
        // `index.html` → `dist/index.html` without frontmatter.
        let project_root = tempfile::tempdir().unwrap();
        let dist = tempfile::tempdir().unwrap();

        let pages_dir = project_root.path().join("pages");
        fs::create_dir_all(&pages_dir).unwrap();
        fs::write(
            pages_dir.join("index.html"),
            "<!doctype html><html><body>Home</body></html>",
        )
        .unwrap();

        let universe = vec![RouteUniverseEntry {
            url_path: "/".into(),
            output_path: PathBuf::from("index.html"),
            route_key: "/".into(),
            static_html: true,
            source_path: Some(PathBuf::from("pages/index.html")),
        }];

        render_all(RendererInput {
            bundle_path: PathBuf::from("/dev/null"),
            sourcemap_path: PathBuf::from("/dev/null"),
            manifest: dummy_manifest(),
            dist_dir: dist.path().to_path_buf(),
            project_root: project_root.path().to_path_buf(),
            route_universe: universe,
            prerender_map: BTreeMap::new(),
            backend: stub_backend(|_| panic!("backend must not be called")),
            request_timeout: None,
            prod_head_assets: None,
        })
        .expect("render_all should succeed");

        let written = fs::read_to_string(dist.path().join("index.html")).unwrap();
        assert!(written.contains("Home"), "body content must be preserved");
    }

    mod authored_spans {
        use super::*;

        const FIELD: &str =
            "export function Field() {\n  return <input autoComplete=\"off\" />;\n}\n";

        /// A project with `components/field.tsx`, and a bundle map whose
        /// source points at the bundler's staged copy of it (`zfb-bundler-*`),
        /// exactly as esbuild records it. Bundle line 9 col 5 maps to the
        /// copy's line 2 col 10; bundle line 20 col 1 maps into node_modules.
        fn fixture(staged_content: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
            let tmp = tempfile::tempdir().unwrap();
            let project = tmp.path().join("site");
            fs::create_dir_all(project.join("components")).unwrap();
            fs::write(project.join("components/field.tsx"), FIELD).unwrap();
            let out = project.join(".zfb-build");
            fs::create_dir_all(&out).unwrap();

            let mut builder = sourcemap::SourceMapBuilder::new(None);
            let staged = builder.add_source("../../zfb-bundler-AbC123/components/field.tsx");
            builder.set_source_contents(staged, Some(staged_content));
            builder.add_raw(8, 4, 1, 9, Some(staged), None, false);
            let internal =
                builder.add_source("../node_modules/@takazudo/zfb/src/zudo-react/render-html.ts");
            builder.set_source_contents(internal, Some("// renderer"));
            builder.add_raw(19, 0, 66, 8, Some(internal), None, false);
            let mut buf = Vec::new();
            builder.into_sourcemap().to_writer(&mut buf).unwrap();
            let map_path = out.join("bundle.mjs.map");
            fs::write(&map_path, buf).unwrap();
            (tmp, project, map_path)
        }

        fn fail_with(body: String, project: &Path, map_path: PathBuf) -> RendererError {
            let dist = tempfile::tempdir().unwrap();
            let body = body.into_bytes();
            render_all(RendererInput {
                bundle_path: map_path.with_extension(""),
                sourcemap_path: map_path,
                manifest: dummy_manifest(),
                dist_dir: dist.path().to_path_buf(),
                project_root: project.to_path_buf(),
                route_universe: vec![RouteUniverseEntry {
                    url_path: "/".into(),
                    output_path: PathBuf::from("index.html"),
                    route_key: "/".into(),
                    static_html: false,
                    source_path: None,
                }],
                prerender_map: BTreeMap::new(),
                backend: stub_backend(move |_| HttpResponseLike {
                    status: 500,
                    content_type: "text/plain".into(),
                    body: body.clone(),
                    ..Default::default()
                }),
                request_timeout: None,
                prod_head_assets: None,
            })
            .unwrap_err()
        }

        const MESSAGE: &str = "[zfb-runtime] render threw for \"/\": ZR_PROP_DIALECT: input.autoComplete (use `autocomplete` instead of `autoComplete`) at root in static render\nTypeError: ZR_PROP_DIALECT\n    at fail (file:///zfb/bundle.mjs:20:1)";

        fn diagnostic_line(site: &str) -> String {
            format!(
                "\n[zfb-render-diagnostic] {{\"code\":\"ZR_PROP_DIALECT\",\"path\":\"root\",\"component\":\"static render\",\"spelling\":{{\"name\":\"autoComplete\",\"suggestion\":\"autocomplete\"}}{site}}}"
            )
        }

        #[test]
        fn generated_site_maps_to_the_authored_project_file() {
            let (_tmp, project, map_path) = fixture(FIELD);
            let site = r#","site":{"kind":"generated","specifier":"file:///zfb/bundle.mjs","line":9,"column":5}"#;
            let err = fail_with(
                format!("{MESSAGE}{}", diagnostic_line(site)),
                &project,
                map_path,
            );
            let display = err.to_string();
            let RendererError::RenderFailed {
                body,
                user_location,
                internal_location,
                diagnostic,
                ..
            } = err
            else {
                unreachable!("expected RenderFailed");
            };
            assert_eq!(user_location.as_deref(), Some("components/field.tsx:2:10"));
            assert_eq!(internal_location, None);
            assert_eq!(body, MESSAGE);
            let diagnostic = diagnostic.expect("structured diagnostic");
            assert_eq!(diagnostic.code, "ZR_PROP_DIALECT");
            assert_eq!(diagnostic.path, "root");
            assert_eq!(diagnostic.component, "static render");
            assert_eq!(
                diagnostic.spelling,
                Some(PropSpelling {
                    name: "autoComplete".into(),
                    suggestion: Some("autocomplete".into()),
                })
            );
            assert!(
                display.contains(
                    "): [zudo-react] ZR_PROP_DIALECT render static-render root: use `autocomplete` instead of `autoComplete` — at components/field.tsx:2:10\n[zfb-runtime] render threw"
                ),
                "{display}"
            );
            assert!(!display.contains("zfb-bundler-"), "{display}");
            assert!(!display.contains("zfb-render-diagnostic"), "{display}");
        }

        #[test]
        fn preprocessed_copy_is_never_labelled_authored() {
            let (_tmp, project, map_path) = fixture("// rewritten by a preprocessor\n");
            let site = r#","site":{"kind":"generated","specifier":"file:///zfb/bundle.mjs","line":9,"column":5}"#;
            let err = fail_with(
                format!("{MESSAGE}{}", diagnostic_line(site)),
                &project,
                map_path,
            );
            let display = err.to_string();
            let RendererError::RenderFailed {
                user_location,
                internal_location,
                diagnostic,
                ..
            } = err
            else {
                unreachable!("expected RenderFailed");
            };
            assert_eq!(user_location, None);
            assert_eq!(
                internal_location.as_deref(),
                Some("node_modules/@takazudo/zfb/src/zudo-react/render-html.ts:67:9")
            );
            assert!(diagnostic.is_some());
            assert!(!display.contains(" — at "), "{display}");
        }

        #[test]
        fn structural_fallback_keeps_the_throw_frame_only_as_internal_cause() {
            let (_tmp, project, map_path) = fixture(FIELD);
            for site in [
                "",
                // A site that resolves outside the project.
                r#","site":{"kind":"generated","specifier":"file:///zfb/bundle.mjs","line":20,"column":1}"#,
            ] {
                let err = fail_with(
                    format!("{MESSAGE}{}", diagnostic_line(site)),
                    &project,
                    map_path.clone(),
                );
                let display = err.to_string();
                let RendererError::RenderFailed {
                    user_location,
                    internal_location,
                    diagnostic,
                    ..
                } = err
                else {
                    unreachable!("expected RenderFailed");
                };
                assert_eq!(user_location, None, "{site}");
                assert_eq!(
                    internal_location.as_deref(),
                    Some("node_modules/@takazudo/zfb/src/zudo-react/render-html.ts:67:9"),
                    "{site}"
                );
                assert!(diagnostic.is_some());
                assert!(!display.contains(" — at "), "{display}");
                assert!(
                    display.contains(" — internal frame node_modules/"),
                    "{display}"
                );
            }
        }

        #[test]
        fn third_party_and_offset_sites_stay_structural() {
            let (_tmp, project, map_path) = fixture(FIELD);
            for site in [
                // jsx() inside node_modules.
                r#","site":{"kind":"generated","specifier":"file:///zfb/bundle.mjs","line":20,"column":1}"#,
                // No mapping on the call's own generated line.
                r#","site":{"kind":"generated","specifier":"file:///zfb/bundle.mjs","line":12,"column":3}"#,
                // Another module's coordinates.
                r#","site":{"kind":"generated","specifier":"file:///zfb/other.mjs","line":9,"column":5}"#,
            ] {
                let err = fail_with(
                    format!("{MESSAGE}{}", diagnostic_line(site)),
                    &project,
                    map_path.clone(),
                );
                let RendererError::RenderFailed { user_location, .. } = err else {
                    unreachable!("expected RenderFailed");
                };
                assert_eq!(user_location, None, "{site}");
            }
        }

        #[test]
        fn compiler_source_site_is_reported_when_the_file_exists() {
            let (_tmp, project, map_path) = fixture(FIELD);
            let site =
                r#","site":{"kind":"source","file":"components/field.tsx","line":2,"column":10}"#;
            let err = fail_with(
                format!("{MESSAGE}{}", diagnostic_line(site)),
                &project,
                map_path.clone(),
            );
            let RendererError::RenderFailed { user_location, .. } = err else {
                unreachable!("expected RenderFailed");
            };
            assert_eq!(user_location.as_deref(), Some("components/field.tsx:2:10"));

            let missing =
                r#","site":{"kind":"source","file":"components/gone.tsx","line":2,"column":10}"#;
            let err = fail_with(
                format!("{MESSAGE}{}", diagnostic_line(missing)),
                &project,
                map_path,
            );
            let RendererError::RenderFailed { user_location, .. } = err else {
                unreachable!("expected RenderFailed");
            };
            assert_eq!(user_location, None);
        }

        #[test]
        fn plain_errors_prefer_an_authored_frame_and_sanitize_internal_ones() {
            let (_tmp, project, map_path) = fixture(FIELD);
            let body = "Error: x\n    at a (file:///zfb/bundle.mjs:20:1)\n    at b (file:///zfb/bundle.mjs:9:5)";
            let RendererError::RenderFailed {
                user_location,
                internal_location,
                ..
            } = fail_with(body.into(), &project, map_path.clone())
            else {
                unreachable!("expected RenderFailed");
            };
            assert_eq!(user_location.as_deref(), Some("components/field.tsx:2:10"));
            assert_eq!(internal_location, None);

            let body = "Error: x\n    at a (file:///zfb/bundle.mjs:20:1)";
            let err = fail_with(body.into(), &project, map_path);
            let display = err.to_string();
            let RendererError::RenderFailed {
                user_location,
                internal_location,
                ..
            } = err
            else {
                unreachable!("expected RenderFailed");
            };
            assert_eq!(user_location, None);
            assert_eq!(
                internal_location.as_deref(),
                Some("node_modules/@takazudo/zfb/src/zudo-react/render-html.ts:67:9")
            );
            assert!(
                display.contains(" — internal frame node_modules/"),
                "{display}"
            );
        }

        #[test]
        fn classify_path_traces_workspace_mirrors_and_rejects_unknown_files() {
            let (_tmp, project, _map) = fixture(FIELD);
            let staging = Path::new("/tmp/zfb-shadow-session-1/apps/site/components/field.tsx");
            assert_eq!(
                classify_path(staging, Some(FIELD), &project),
                FrameOrigin::Authored("components/field.tsx".into())
            );
            assert_eq!(
                classify_path(
                    Path::new("/tmp/zfb-bundler-x/entry.mjs"),
                    Some("x"),
                    &project
                ),
                FrameOrigin::Internal("<generated>/entry.mjs".into())
            );
            assert_eq!(
                classify_path(Path::new("/Users/me/lib/util.ts"), None, &project),
                FrameOrigin::Internal("external/util.ts".into())
            );
        }

        fn diagnostic(
            code: &str,
            component: &str,
            path: &str,
            spelling: Option<(&str, Option<&str>)>,
        ) -> RenderDiagnostic {
            RenderDiagnostic {
                code: code.into(),
                path: path.into(),
                component: component.into(),
                spelling: spelling.map(|(name, suggestion)| PropSpelling {
                    name: name.into(),
                    suggestion: suggestion.map(Into::into),
                }),
                site: None,
            }
        }

        #[test]
        fn summary_line_matches_the_client_reporter_shape() {
            assert_eq!(
                diagnostic("ZR_PROP_DIALECT", "Search", "root[1][0]", Some(("charSet", Some("charset")))).summary_line(),
                "[zudo-react] ZR_PROP_DIALECT render Search root[1][0]: use `charset` instead of `charSet`"
            );
            assert_eq!(
                diagnostic("ZR_PROP_DIALECT", "static render", "root", Some(("strokeWidth", None))).summary_line(),
                "[zudo-react] ZR_PROP_DIALECT render static-render root: `strokeWidth` is not a supported spelling"
            );
            assert_eq!(
                diagnostic("ZR_TAG", "static render", "root", None).summary_line(),
                "[zudo-react] ZR_TAG render static-render root: render failed"
            );
        }

        #[test]
        fn summary_line_escapes_hostile_fields_and_keeps_paths_private() {
            let line = diagnostic(
                "ZR_X\n\u{1b}[31m",
                "Evil\ncomponent",
                "/Users/me/secret/project/pages/index.tsx:3:1",
                Some(("onClick\n<script>", Some("on:click`\u{0}"))),
            )
            .summary_line();
            assert_eq!(
                line,
                "[zudo-react] ZR_UNKNOWN render [component] [path]: render failed"
            );
            assert!(!line.contains('\n') && !line.contains('\u{1b}'));

            let detail = render_failed_detail(
                "message\n    at fail (file:///zfb/bundle.mjs:1:1)",
                None,
                Some("node_modules/@takazudo/zfb/src/zudo-react/render-html.ts:67:9"),
                Some(&diagnostic(
                    "ZR_PROP_DIALECT",
                    "static render",
                    "root",
                    Some(("autoComplete", Some("autocomplete"))),
                )),
            );
            let (summary, rest) = detail.split_once('\n').unwrap();
            assert_eq!(
                summary,
                "[zudo-react] ZR_PROP_DIALECT render static-render root: use `autocomplete` instead of `autoComplete` — internal frame node_modules/@takazudo/zfb/src/zudo-react/render-html.ts:67:9"
            );
            assert_eq!(rest, "message\n    at fail (file:///zfb/bundle.mjs:1:1)");
        }

        #[test]
        fn unparsable_diagnostic_line_is_left_in_the_body() {
            let body = format!("{MESSAGE}\n[zfb-render-diagnostic] {{not json");
            assert_eq!(split_render_diagnostic(&body), (body.clone(), None));
        }
    }
}
