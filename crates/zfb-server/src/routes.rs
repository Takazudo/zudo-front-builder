//! Axum routes for the dev server.
//!
//! ## Route map
//!
//! - `GET /assets/*path` — static files served via
//!   [`tower_http::services::ServeDir`] from `<dist_root>/assets/`, or —
//!   when `dev_assets_root` is set (`zfb dev`, issue #1189) — from
//!   `<dev_assets_root>/assets/` first, then the live
//!   `<public_root>/assets/` (issue #4233, framework-reserved names
//!   refused), then `<dist_root>/assets/` as a seed fallback (only when
//!   `dev_dist_seed`). This reserved mount intercepts every `/assets/*`
//!   request, so the page waterfall's `public/` leg below never sees one.
//!   See [`crate::assets_containment`].
//! - `GET /__zfb/livereload.js` — bundled JS that opens a WebSocket
//!   connection back to this server. Always served with
//!   `Cache-Control: no-store`.
//! - `GET /__zfb/reload/ws` — browser live-reload WebSocket.
//! - `GET /__zfb/reload` — SSE event stream for tooling. See
//!   [`crate::livereload::sse_response`].
//! - `GET /__zfb/ready` — Dev-only JSON snapshot of framework-owned asset
//!   publication readiness.
//! - `GET /` and `GET /*path` — render HTML out of the in-memory page
//!   cache, then fall back to `<html_root>/...`, then `<public_root>/...`,
//!   and finally — in Dev only, as a last resort before the dev 404 — the
//!   prebuilt `<dist_root>/...` boot-lazy seed. In `zfb dev` `html_root`
//!   is a dev-only scratch dir kept separate from the production
//!   `dist_root` (#534), and the `dist_root` leg serves the last
//!   `zfb build` output as the cold-cache seed until dev re-renders the
//!   route into `html_root` (#1057 / #1182); it sits AFTER `public_root`
//!   (#1390) so a live `public/` edit is never shadowed by a stale build
//!   copy of the same file. Preview / Embed set `html_root == dist_root`,
//!   so the earlier `html_root` probe already covers `dist_root` and the
//!   Dev-gated seed leg is skipped. The `public/` directory has NO URL
//!   prefix — `public/logo.svg` is reachable at `/logo.svg`, matching the
//!   production layout `zfb build` produces (`copy_public_dir` copies
//!   straight into `dist/`).
//!
//! ## Page key / static-file resolution
//!
//! For a request to `/blog/foo` we look up the page cache in this order:
//!
//! 1. `/blog/foo`
//! 2. `/blog/foo/index.html`
//! 3. `/blog/foo/` (trailing slash — useful when the renderer keys by
//!    directory-style path)
//!
//! For a request to `/` we look up `/` and then `/index.html`. First
//! hit wins. If the cache misses, we then try `<html_root>/<path>` and
//! `<html_root>/<path>/index.html` on disk, then `<public_root>/<path>`
//! as a verbatim static-file read, then — in Dev only — the prebuilt
//! `<dist_root>/<path>` / `<dist_root>/<path>/index.html` boot-lazy seed.
//! Only after all layers miss do we return [`DEV_404_BODY`]. In Dev with a
//! [`crate::dev_404_diagnostics`] provider, that 404 also carries an
//! `x-zfb-dev-404-reason` header and a matching body paragraph.
//!
//! Precedence (highest first): plugin dev-middleware → page cache →
//! html_root → public directory → dist_root (Dev-only boot-lazy seed) →
//! 404. A `pages/foo.tsx` route therefore always wins over a same-named
//! `public/foo` file, and a live `public/` edit wins over a stale
//! prebuilt `dist/` copy of the same file (#1390).
//!
//! All HTML responses (including 404) go through
//! [`crate::inject::inject_livereload_with_prefix`] before being
//! returned, so every served page wires itself up to the live-reload
//! SSE stream — with the right URL when the dev server runs under a
//! `base` prefix.
//!
//! ## `base` prefix mounting (issue #229)
//!
//! When the project's `zfb.config.ts` declares `base: "/foo/"`, the
//! whole route table moves under `/foo`:
//!
//! - `GET /foo/` and `GET /foo/<route>` serve the rendered page (with
//!   the same `dist/` + `public/` disk fallback chain described above,
//!   so `public/logo.svg` is reachable at `/foo/logo.svg`),
//! - `GET /foo/assets/<file>` serves built static assets from
//!   `<dist_root>/assets/` (or the layered dev roots above — so
//!   `public/assets/x.png` answers `/foo/assets/x.png` in dev),
//! - `GET /foo/__zfb/livereload.js` and `GET /foo/__zfb/reload` serve
//!   live-reload (and the injected `<script src>` matches),
//! - plugin-registered dev-middleware paths are auto-prefixed too
//!   (a plugin that calls `ctx.register("/api/echo")` is reached at
//!   `GET /foo/api/echo`; the plugin handler still receives
//!   `/api/echo` without the `base` prefix in `req.url`).
//!
//! Bare `GET /` redirects to `GET /<base>/` so a developer who
//! navigated to the root sees the home page rather than a confusing
//! 404. Other unprefixed paths fall through to a 404 body that hints
//! at the configured base. The redirect is only emitted when the
//! requested path is exactly `/` to avoid the `/foo/` → `/foo/` loop
//! the issue's review explicitly called out.
//!
//! When `base` is `None` or `"/"` the route table is identical to the
//! pre-`base` build byte-for-byte.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Component, PathBuf};
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{Path as AxumPath, State};
use axum::http::{header, Extensions, HeaderMap, HeaderValue, Method, Request, StatusCode, Uri};
use axum::middleware::{from_fn_with_state, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{any, get};
use axum::Router;
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use serde::Serialize;
use tokio::sync::RwLock;
use tower_http::trace::TraceLayer;
use zfb_types::escape_html;

use crate::assets_containment::{ContainedAssetsService, RootPolicy};
use crate::embed_handlers::EmbedHandlerSet;
use crate::inject::inject_livereload_with_prefix;
use crate::livereload::{sse_response, websocket_session, ReloadTx};
use crate::plugin_middleware::{
    dispatch_plugin, origin_gate, DevMiddlewareSet, PluginDispatchAttempt,
};
use crate::redirects::{RedirectOutcome, Redirects};
use crate::ssr::{SsrRequest, SsrRouteSet};

/// HTML body returned when a page is not in the cache.
///
/// This is intentionally a dev-mode "did you forget to add a route?"
/// affordance — production builds emit static files and never hit this
/// path. It still gets the live-reload script injected so the tab will
/// auto-refresh once the missing page lands.
pub const DEV_404_BODY: &str = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>zfb dev — 404</title></head><body><h1>404 — page not in cache</h1><p>The dev server has no rendered HTML for this URL. If you just added the page, the rebuild may still be in flight.</p></body></html>";

pub(crate) const DEV_DOCUMENT_SOURCE_HEADER: &str = "x-zfb-dev-document-source";

/// One cached page entry: the rendered body plus an optional explicit
/// `Content-Type`. When `content_type` is `None`, the server derives
/// one from the cache key's file extension via
/// [`content_type_for_extension`].
///
/// The body is stored as raw bytes (`Vec<u8>`) so binary responses
/// (images, fonts, WASM, …) can flow through the cache without
/// requiring valid UTF-8.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedPage {
    /// Body to send back to the browser. Stored as raw bytes so binary
    /// responses (images, fonts, WASM, …) are supported without
    /// requiring UTF-8.
    pub body: Vec<u8>,
    /// Optional explicit `Content-Type` (typically supplied by a page's
    /// `export const contentType = "…"` frontmatter via Sub 1's
    /// extractor). `None` means "derive from the URL/extension".
    pub content_type: Option<String>,
}

impl CachedPage {
    /// Convenience: build an HTML cache entry from a `String` (or
    /// `&str`) with no explicit content-type override (the server will
    /// derive one).
    pub fn html(body: impl Into<String>) -> Self {
        Self {
            body: body.into().into_bytes(),
            content_type: None,
        }
    }

    /// Build a cache entry from raw bytes with no explicit content-type
    /// override. Use this for binary responses (images, fonts, WASM, …).
    pub fn bytes(body: impl Into<Vec<u8>>) -> Self {
        Self {
            body: body.into(),
            content_type: None,
        }
    }
}

/// In-memory cache of rendered pages keyed by URL path.
///
/// Keys are the leading-slash URL path the browser asked for, e.g.
/// `/`, `/blog/foo`, `/blog/foo/index.html`, `/sitemap.xml`. The bin
/// crate populates this from the orchestrator's render outputs.
///
/// Wrapped in an `Arc<RwLock<...>>` so route handlers can read
/// concurrently while the bin crate's rebuild loop holds a write
/// briefly to swap in fresh entries.
///
/// ## Non-HTML pages (Sub 49)
///
/// Each entry is a [`CachedPage`] carrying both the rendered body and
/// an optional `content_type` override. Pages that opt into non-HTML
/// output (e.g. `pages/sitemap.xml.tsx` or a feed page that sets
/// `export const contentType = "application/rss+xml"`) live in this
/// same cache with the appropriate URL key — the dev server reads
/// `content_type` to set the response header rather than always
/// returning `text/html`.
#[derive(Clone, Default)]
pub struct PageCache {
    inner: Arc<RwLock<HashMap<String, CachedPage>>>,
}

impl PageCache {
    /// Construct an empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert or replace an HTML entry. `key` should be the
    /// leading-slash URL path the browser will use (e.g. `/blog/foo`).
    /// Equivalent to [`insert_with_content_type`](Self::insert_with_content_type)
    /// with `content_type = None`.
    pub async fn insert(&self, key: impl Into<String>, body: impl Into<String>) {
        self.inner
            .write()
            .await
            .insert(key.into(), CachedPage::html(body));
    }

    /// Insert or replace an entry, optionally overriding the
    /// `Content-Type` the dev server uses for this URL. Pass `None`
    /// for `content_type` to let the server derive it from the URL's
    /// file extension.
    ///
    /// `body` is accepted as a `String` (or `&str`); for binary bodies
    /// use [`insert_bytes_with_content_type`](Self::insert_bytes_with_content_type).
    pub async fn insert_with_content_type(
        &self,
        key: impl Into<String>,
        body: impl Into<String>,
        content_type: Option<String>,
    ) {
        self.inner.write().await.insert(
            key.into(),
            CachedPage {
                body: body.into().into_bytes(),
                content_type,
            },
        );
    }

    /// Insert or replace an entry with a raw-bytes body, optionally
    /// overriding the `Content-Type`. Use this for binary responses
    /// (images, fonts, WASM, …) where the body is not valid UTF-8.
    pub async fn insert_bytes_with_content_type(
        &self,
        key: impl Into<String>,
        body: impl Into<Vec<u8>>,
        content_type: Option<String>,
    ) {
        self.inner.write().await.insert(
            key.into(),
            CachedPage {
                body: body.into(),
                content_type,
            },
        );
    }

    /// Replace the entire cache atomically with the contents of
    /// `entries`.
    pub async fn replace_all<I, K, V>(&self, entries: I)
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        let new_map: HashMap<String, CachedPage> = entries
            .into_iter()
            .map(|(k, v)| (k.into(), CachedPage::html(v)))
            .collect();
        *self.inner.write().await = new_map;
    }

    /// Remove all entries whose key is in `keys`.
    ///
    /// Intended for invalidating stale routes when the dev pipeline prunes
    /// a globally-vanished output path (issue #804). Each `key` should
    /// match the leading-slash URL the entry was inserted under (e.g.
    /// `/blog/foo`). Unknown keys are silently ignored.
    pub async fn remove<I, K>(&self, keys: I)
    where
        I: IntoIterator<Item = K>,
        K: AsRef<str>,
    {
        let mut map = self.inner.write().await;
        for key in keys {
            map.remove(key.as_ref());
        }
    }

    /// Look up `key` and return the entry if present.
    pub async fn get(&self, key: &str) -> Option<CachedPage> {
        self.inner.read().await.get(key).cloned()
    }
}

/// Convert a URL path's trailing extension into a default
/// `Content-Type`.
///
/// The returned string is the value to plug into the response's
/// `Content-Type` header. The catch-all is `application/octet-stream`
/// so the browser doesn't sniff an unknown body as HTML and execute
/// scripts inside it. Pages that need an exotic extension should set
/// `export const contentType = "…"` in their frontmatter and rely on
/// the [`CachedPage::content_type`] override path instead.
///
/// Uses the [`mime_guess`] crate for the actual MIME lookup so the
/// table stays up-to-date without manual maintenance. A small set of
/// overrides is applied on top for extensions where `mime_guess` would
/// omit a required `charset` parameter or return a non-canonical
/// string for our use-case:
///
/// - `html`/`htm`, `txt`, `css`, `js`/`mjs`/`cjs` all get an explicit
///   `; charset=utf-8` suffix appended.
/// - `map` is canonicalised to `application/json` (source maps).
/// - `webmanifest` → `application/manifest+json`.
/// - `rss` → `application/rss+xml`.
/// - `atom` → `application/atom+xml`.
/// - `wasm` → `application/wasm` (mime_guess may return
///   `application/wasm` or miss it on older databases).
pub fn content_type_for_extension(extension: &str) -> String {
    // Hard-coded overrides take precedence — these are extensions where
    // mime_guess does not include a charset suffix we need, returns a
    // non-canonical type, or is absent from the database.
    let ext = extension.to_ascii_lowercase();
    match ext.as_str() {
        // Text types that need explicit charset.
        "html" | "htm" => return "text/html; charset=utf-8".to_string(),
        "txt" => return "text/plain; charset=utf-8".to_string(),
        "css" => return "text/css; charset=utf-8".to_string(),
        "js" | "mjs" | "cjs" => return "application/javascript; charset=utf-8".to_string(),
        // Generic XML: mime_guess returns "text/xml" but RFC 3023 /
        // RFC 7303 prefers "application/xml" for XML not intended as
        // a browser-rendered document. Keep the more correct type.
        "xml" => return "application/xml".to_string(),
        // Specialised XML subtypes not carried by the mime database.
        "rss" => return "application/rss+xml".to_string(),
        "atom" => return "application/atom+xml".to_string(),
        // Canonical JSON variants.
        "map" => return "application/json".to_string(),
        "webmanifest" => return "application/manifest+json".to_string(),
        // WASM (some older mime databases miss this).
        "wasm" => return "application/wasm".to_string(),
        _ => {}
    }

    // Delegate everything else to mime_guess. It handles images, fonts,
    // video/audio, PDF, and hundreds of other types without any
    // maintenance burden on our side.
    mime_guess::from_ext(&ext)
        .first_raw()
        .unwrap_or("application/octet-stream")
        .to_string()
}

/// Pick the `Content-Type` for a page-cache entry, applying the
/// documented precedence:
///
/// 1. The entry's `content_type` override, if `Some`,
/// 2. else [`content_type_for_extension`] applied to `url_path`'s
///    trailing extension,
/// 3. else `application/octet-stream` (the catch-all of
///    [`content_type_for_extension`]).
///
/// `url_path` is the URL the page was served at (with or without a
/// leading slash); only its trailing component matters for the
/// extension lookup.
pub fn resolve_content_type(entry: &CachedPage, url_path: &str) -> String {
    if let Some(ct) = &entry.content_type {
        return ct.clone();
    }
    let basename = url_path.rsplit('/').next().unwrap_or(url_path);
    let ext = basename.rsplit_once('.').map(|(_, ext)| ext).unwrap_or("");
    if ext.is_empty() {
        // Pages served at extensionless URLs (`/about`, `/`) are HTML
        // by convention. `content_type_for_extension`'s fallback is
        // `application/octet-stream` (safer for unknown asset types),
        // so we hard-code the HTML default here instead of leaning on
        // the helper's fallback.
        return "text/html; charset=utf-8".to_string();
    }
    content_type_for_extension(ext)
}

/// Shared state for the route handlers.
#[derive(Clone)]
pub struct AppState {
    /// Server mode — gates Dev-only behaviour at request time
    /// (live-reload script injection, `/__zfb/reload` SSE endpoint,
    /// `/__zfb/livereload.js` script endpoint, default
    /// `Cache-Control: no-store` on HTML). Defaults to
    /// [`crate::ServerMode::Dev`] for parity with the historical
    /// behaviour of `serve_with_listener` callers (the `zfb dev` and
    /// integration-test paths). The embed builder threads its own
    /// `mode` value through verbatim.
    pub mode: crate::ServerMode,
    /// Page cache that renderers populate.
    pub pages: PageCache,
    /// Live-reload broadcast sender — cloned per subscription.
    pub broadcast: ReloadTx,
    /// The rebuild failures a newly connected live-reload client is sent
    /// first (cli-4). Empty outside Dev.
    pub dev_errors: crate::livereload::DevErrorState,
    /// Optional plugin dev-middleware set. `None` when no user plugins
    /// declared a `devMiddleware` hook.
    pub plugins: Option<DevMiddlewareSet>,
    /// Optional plugin-injected synthetic-route set (#255). `None`
    /// when no plugin called `injectRoute` from the new `setup`
    /// hook. The dev router checks this on every page-cache miss
    /// to surface the matched entrypoint (full evaluation through
    /// the page renderer lands in a follow-up).
    pub injected_routes: Option<crate::injected_routes::InjectedRouteSet>,
    /// Request-time SSR routes (issue #367 / Gap 1, live update issue #807).
    /// `None` when the project has no `prerender = false` pages. When `Some`,
    /// the page handler dispatches matched URLs through this set BEFORE
    /// consulting the page cache — see the precedence contract on
    /// [`crate::ssr`] for the full ordering.
    ///
    /// Wrapped in `Arc<RwLock<Option<SsrRouteSet>>>` so the per-tick
    /// renderer reload can swap in a fresh route set mid-session.
    pub ssr_routes: Option<crate::ssr::SsrRoutesHandle>,
    /// Embed-API handler set populated by
    /// [`crate::ServerBuilder::with_ssr_handler`] (#372). `None` in the
    /// `zfb dev` / `zfb preview` paths; `Some` when a Rust host
    /// registered one or more handlers. Dispatched in [`serve_page`]
    /// after plugin dev-middleware but before the SSR dispatcher, so a
    /// handler claiming the same path as a runtime-rendered page wins.
    pub embed_handlers: Option<EmbedHandlerSet>,
    /// Build output directory. Used for `/assets/*` serving (mounted at
    /// `<dist_root>/assets/`). The PRIMARY HTML page-cache disk fallback
    /// lives on [`html_root`](Self::html_root) so dev's per-route renders
    /// target a separate directory from the production `outDir` (issue
    /// #534); this `dist_root` is probed only as a LAST-resort, Dev-gated
    /// boot-lazy seed in `serve_page` (after BOTH the `html_root` and
    /// `public_root` misses — issues #1057 / #1182 / #1390), serving the
    /// last `zfb build` output until dev re-renders the route into
    /// `html_root`. It sits after `public_root` so a live `public/` edit
    /// is never shadowed by a stale prebuilt copy (#1390). For Preview /
    /// Embed callers `html_root == dist_root`, so the primary probe
    /// already covers it and the Dev-gated seed leg is skipped.
    pub dist_root: std::path::PathBuf,
    /// Optional isolated dev-assets root (issue #1189). When `Some`,
    /// `/assets/*` is served from `<dev_assets_root>/assets/` FIRST, then
    /// from the live `<public_root>/assets/` (issue #4233), and falls back to
    /// `<dist_root>/assets/` (only when [`dev_dist_seed`](Self::dev_dist_seed))
    /// for anything not found there.
    /// `zfb dev` writes its STABLE assets (`styles.css`, `islands.js`,
    /// island chunks, `client/*.js`) into the isolated root so a concurrent
    /// `zfb build` that wipes `dist/` cannot 404 the dev-served stylesheet;
    /// the `dist_root` fallback still serves a boot-lazy prebuilt seed's
    /// HASHED assets (the namespaces never collide). `None` (preview /
    /// embed / tests) keeps the historical single-root `dist_root` mount.
    pub dev_assets_root: Option<std::path::PathBuf>,
    /// Whether Dev may read the prebuilt `dist_root` at all (issue #3344).
    /// `false` (`zfb dev` under a scratch dir) skips the `read_from_dist`
    /// seed leg in [`serve_page`] and drops the `<dist_root>/assets/` layer
    /// behind `dev_assets_root` and `<public_root>/assets/`. So a file
    /// deleted from `public/assets/` 404s without a seed, but with a seed
    /// falls back to the seed's stale `zfb build` copy until the next build
    /// (dev never cleans the seed). No effect outside `ServerMode::Dev`.
    pub dev_dist_seed: bool,
    /// On-disk page root used as the page-cache fallback in
    /// `serve_page`. `<html_root>/<path>/index.html` and
    /// `<html_root>/<path>` are probed when the in-memory cache misses
    /// (issue #534). For preview / embed callers this is the same as
    /// [`dist_root`](Self::dist_root); for `zfb dev` this points at a
    /// dev-only directory so dev no longer overwrites the production
    /// build output `pnpm preview` later serves.
    pub html_root: std::path::PathBuf,
    /// Project public-static directory. Used as a final on-disk fallback
    /// after the page cache and dist directory miss, so that user files
    /// in `public/` are reachable at the site root (e.g.
    /// `public/logo.svg` → `/logo.svg`). Matches the production layout
    /// that `zfb build` produces by copying `public/*` straight into
    /// `dist/`. Its `assets/` subtree is unreachable through that
    /// fallback (the `/assets` mount claims the URLs), so in `zfb dev` it
    /// is also a layer of the `/assets` mount (issue #4233).
    pub public_root: std::path::PathBuf,
    /// Canonical mount prefix from `zfb.config.ts`'s `base` field, as
    /// returned by [`zfb_types::dev_mount_prefix`]. `None` means the
    /// dev server mounts everything at root (the no-base case);
    /// `Some("/foo")` (leading slash, no trailing slash) means the
    /// page handlers serve content under `/foo/...` and the injected
    /// live-reload script URL points at `/foo/__zfb/livereload.js`.
    pub base_prefix: Option<String>,
    /// Mirror of `zfb.config.ts`'s `trailingSlash` field. When true,
    /// the in-flight base-rewrite pass (sub #234 /
    /// zudolab/zudo-doc#1579) appends `/` to extensionless absolute
    /// hrefs after prefixing, so dev preview matches the canonical
    /// trailing-slash URL shape that `zfb build` emits to disk.
    pub trailing_slash: bool,

    /// Optional shared handle to the current dev-mode islands bundle URL
    /// (issue #377). When `Some` and the islands slot is `Published`,
    /// every served HTML response in [`crate::ServerMode::Dev`] mode
    /// has a `<script type="module" src="<url>"></script>` spliced into
    /// `<head>` via [`zfb_build::head_inject::inject_prod_head_assets`].
    /// `None` (outer), `Pending`, and `NotExpected` all fall back to "no
    /// injection" — projects without `"use client"` components must
    /// not ship a script tag pointing at a non-existent bundle.
    ///
    /// Gated to Dev mode at the response-shaping site: Preview / Embed
    /// callers never inject even if they accidentally pass a non-`None`
    /// handle, so the production-shaped response contract is preserved.
    pub islands_bundle_url: Option<crate::IslandsBundleUrl>,

    /// Optional shared handle to the current dev-mode CSS bundle URL
    /// (issue #494 / #498). When `Some` and the inner lock holds `Some(url)`,
    /// every served HTML response in [`crate::ServerMode::Dev`] mode
    /// has a `<link rel="stylesheet" href="<url>">` spliced into
    /// `<head>` via [`zfb_build::head_inject::inject_prod_head_assets`].
    /// `None` (outer) or `None` inside the lock both fall back to "no
    /// injection" — projects with no emitted CSS must not ship a
    /// link tag pointing at a non-existent file.
    ///
    /// Gated to Dev mode at the response-shaping site: Preview / Embed
    /// callers never inject even if they accidentally pass a non-`None`
    /// handle.
    pub css_bundle_url: Option<crate::CssBundleUrl>,

    /// Host-header / Origin allowlist state (issue #931 / #919). Built
    /// from the listener's actual bound address at serve time —
    /// loopback binds carry a disabled validator (allow-everything), so
    /// the default `localhost` setup sees zero behaviour change.
    /// [`build_router`] applies the Host-header layer from this field
    /// (covering BOTH the no-base and base-prefixed construction
    /// branches); [`serve_page`] consults it for the Origin check on
    /// non-GET requests reaching plugin/embed/SSR dispatch.
    pub host_validation: crate::host_validation::HostValidation,

    /// Optional render-on-request hook (issue #1020).
    ///
    /// When `Some` and `mode == ServerMode::Dev`, `serve_page` awaits
    /// this hook on every GET/HEAD request **before** the in-memory page
    /// cache lookup. The hook's job is to ensure `html_root` is fresh;
    /// after it returns the normal `PageCache → html_root → public_root →
    /// dist_root (Dev boot-lazy seed)` waterfall continues unchanged.
    ///
    /// `None` disables the hook (Preview/Embed/tests without a hook); all
    /// existing legs are byte-identical. Snapshotted under a short read
    /// lock and released before the `await` — same discipline as
    /// `ssr_routes`.
    pub render_on_request_hook: Option<crate::render_hook::RenderOnRequestHandle>,

    /// Shared handle to the active `_redirects` ruleset (issue #1546).
    /// `None` = no `_redirects` support for this caller (Preview / Embed /
    /// most tests) — [`serve_page`] skips the leg entirely. See
    /// [`crate::ServeOpts::redirects`] for the full precedence contract.
    pub redirects: Option<crate::RedirectsHandle>,

    /// Dev 404 route diagnosis provider (issue #4783). Consulted only by
    /// the waterfall's final 404 in [`crate::ServerMode::Dev`]; `None`
    /// keeps that 404 byte-identical.
    pub dev_route_diagnostics: Option<crate::DevRouteDiagnosticsHandle>,

    /// Pre-canonicalized forms of the three root paths, computed once at
    /// server startup (perf item #1145-3).  `resolve_within_root` re-
    /// canonicalizes `root` on every disk fallback hit; storing the result
    /// here avoids two blocking-pool syscalls per cache miss.
    ///
    /// `None` (the default, e.g. in unit tests whose root dirs don't exist
    /// on disk) causes `resolve_within_root` to fall back to the original
    /// per-call `tokio::fs::canonicalize` behaviour — behaviour is
    /// byte-identical, only performance differs.
    pub canonical_html_root: Option<std::path::PathBuf>,
    pub canonical_dist_root: Option<std::path::PathBuf>,
    pub canonical_public_root: Option<std::path::PathBuf>,
}

/// Build the axum router for the dev server.
///
/// `state.dist_root` is the build output directory (used for
/// `/assets/*` and as the first on-disk fallback for page misses).
/// `state.public_root` is the project's static assets directory; it
/// is consulted as a per-request on-disk fallback inside [`serve_page`]
/// (no top-level `/public/*` mount — files there appear at the site
/// root, mirroring `zfb build`'s `public/` → `dist/` copy).
///
/// ## Method policy (issue #230)
///
/// Built-in routes keep their existing GET-only semantics:
///
/// - `<base>/__zfb/livereload.js`, `<base>/__zfb/reload`,
///   `<base>/assets/*` are all registered with `get(...)` or via
///   [`ServeDir`] (which is GET/HEAD-only). A non-GET request to any
///   of these surfaces gets a `405 Method Not Allowed` from axum /
///   tower-http directly — those routes are dev-server infrastructure,
///   not user code, and CSRF posture for them must stay tight.
/// - The page-renderer mounts accept ALL methods so user-registered
///   `devMiddleware` handlers can serve `POST`, `PUT`, `DELETE`,
///   `PATCH`, etc. on prefixes they claim. The handler itself in
///   [`serve_page`] still returns `405 Allow: GET, HEAD` if a non-GET
///   request slips through to the page-cache fallback (i.e. no plugin
///   claimed the URL or a plugin returned `Passthrough`). The
///   `public/` on-disk fallback inside `serve_page` is also reached
///   only on the GET/HEAD path, so `POST /favicon.ico` 405s the same
///   way it always did.
///
/// ## Base prefix mounting (issue #229)
///
/// When `state.base_prefix` is `Some(prefix)`, every route is
/// registered at `<prefix>/<route>` directly (livereload, SSE,
/// `/assets/*`, page cache, plugin middleware). A bare `GET /` request
/// is redirected to `<prefix>/`, and any other unprefixed path falls
/// through to a 404 with a one-line hint at the configured base. See
/// the module docs for the complete contract. The `public/` on-disk
/// fallback inside `serve_page` is reached after the page-cache miss,
/// so `public/logo.svg` is served at `<prefix>/logo.svg` just like the
/// production build emits.
///
/// Routes are registered with explicit prefix substitution rather than
/// [`Router::nest`] because the latter has subtle 0.8.x trailing-slash
/// quirks when the inner router contains both a literal `/` route and
/// a `/{*path}` catch-all (the very shape we use). Manual prefix
/// registration is verbose but uniquely well-defined.
pub fn build_router(state: AppState) -> Router {
    let host_validation = state.host_validation.clone();
    let prefix = state.base_prefix.clone();
    let publication_headers = DevPublicationHeaderLayerState {
        mode: state.mode,
        publication_handle: state.islands_bundle_url.clone(),
    };

    let router = match prefix {
        // No base prefix configured — keep the byte-for-byte
        // pre-`base` route table at the root.
        None => build_core_router(state, ""),
        Some(prefix) => {
            // Prefix is canonical: leading slash, no trailing slash (e.g.
            // "/foo"). Build the core route table with the prefix folded into
            // every path, then add the bare `/` redirect and the
            // outside-base 404 fallback.
            let redirect_target = format!("{prefix}/");
            let prefix_for_404 = prefix.clone();
            let mode_for_404 = state.mode;
            let publication_handle_for_404 = state.islands_bundle_url.clone();

            build_core_router(state, &prefix)
                // Bare `/` lands the developer on the home page — but only `/`
                // exactly, never `<prefix>/...`, because the prefixed routes
                // above already catch those and a redirect there would loop.
                // The Uri is extracted so any query string on `/?x=1` is carried
                // through to `<prefix>/?x=1` rather than silently dropped.
                .route(
                    "/",
                    get(move |uri: Uri| {
                        let target = redirect_target.clone();
                        async move {
                            let target = match uri.query() {
                                Some(q) if !q.is_empty() => format!("{target}?{q}"),
                                _ => target,
                            };
                            Redirect::to(&target).into_response()
                        }
                    }),
                )
                // Any other unprefixed path (e.g. an HTML link that forgot the
                // base, or a stale browser cache) gets a 404 with a one-line
                // hint at the configured base. The body is HTML so the
                // live-reload script can pick it up — the 404 disappears once
                // the developer follows the hint.
                .fallback(get(move |uri: Uri| {
                    let prefix = prefix_for_404.clone();
                    let publication_handle = publication_handle_for_404.clone();
                    async move {
                        unprefixed_404_response(
                            &prefix,
                            uri.path(),
                            mode_for_404,
                            publication_handle.as_ref(),
                        )
                    }
                }))
        }
    };

    // Issue #931: the Host-header allowlist layer is applied HERE,
    // after the two construction branches merge, so the no-base AND the
    // base-prefixed route tables are both protected — applying it
    // inside one branch only would pass the localhost smoke test while
    // leaving base-prefixed deployments exposed. No-op (router returned
    // unchanged) when the validator is not enforcing (loopback bind).
    // TraceLayer wraps outermost so rejected requests still get traced.
    let router = crate::host_validation::apply_host_validation_layer(router, host_validation)
        // Body cap owned by `plugin_middleware` (issue #1544) so dev and
        // preview apply the exact same limit — see
        // [`crate::plugin_middleware::PLUGIN_BODY_LIMIT_BYTES`] for the
        // rationale.
        .layer(crate::plugin_middleware::body_limit_layer());
    // Final-response fallback for HTML surfaces that do not pass through
    // `page_response_bytes`: middleware/embed responses, security rejections,
    // and `.html` files under the static assets service. Existing pairs from
    // `page_response_bytes` are never replaced, preserving the one-snapshot
    // page/body invariant. Untrusted plugin/embed pairs are stripped at their
    // dispatch boundaries before reaching this layer.
    let router = if matches!(publication_headers.mode, crate::ServerMode::Dev) {
        router.layer(from_fn_with_state(
            publication_headers,
            annotate_dev_html_publication_headers,
        ))
    } else {
        router
    };
    router.layer(TraceLayer::new_for_http())
}

/// Assemble the core route table — every route prefixed with `prefix`
/// (use `""` for the no-base case so paths stay at the root).
///
/// Plugin dispatch + cache lookup expect UNPREFIXED paths (issue #229
/// contract: a plugin that calls `ctx.register("/api/echo")` is reached
/// at `<prefix>/api/echo` but the handler still sees `req.url =
/// /api/echo`). The page handlers below strip the prefix from the
/// captured wildcard / URI before forwarding into [`serve_page`].
fn build_core_router(state: AppState, prefix: &str) -> Router {
    let dist_assets = state.dist_root.join("assets");
    // Wrap ServeDir with symlink containment: any request whose resolved
    // FS path escapes the assets root (including via symlinks) is rejected
    // with 404 before ServeDir sees it.  See `assets_containment` module.
    //
    // Issue #1189: in `zfb dev` the isolated dev-assets dir is tried first,
    // so a concurrent `zfb build` wiping `dist/` can't 404 dev's stable
    // `/assets/styles.css`. Preview / embed / tests pass
    // `dev_assets_root = None` → single-root mount on `dist/assets/`,
    // byte-identical to before (`zfb build` already copied `public/` there).
    //
    // Issue #4233: the live `public/assets/` is the second dev layer. The
    // reserved `/assets` mount intercepts every `/assets/*` request before the
    // page waterfall's `public/` leg, so without this layer a user file at
    // `public/assets/x.png` 404'd until a `zfb build` copied a stale snapshot
    // into `dist/assets/` (and never under a base prefix, whose build copies
    // to `dist/<base>/assets/`). Read per request: added/edited files serve
    // immediately, a deleted one 404s — or, with a dist seed present, falls
    // back to the seed's stale copy (the seed layer is not cleaned up). It
    // refuses the framework-owned stable names (`RootPolicy::Public`). Not a
    // watch root: asset bytes trigger no livereload.
    //
    // Issue #3344: a scratch-dir dev session (`dev_dist_seed == false`) drops
    // the `dist/assets/` layer — its hashed files carry another build's
    // define. Known limitation: that seed layer stays base-unaware (it reads
    // `dist/assets/`, never `dist/<base>/assets/`).
    let assets_service = match state.dev_assets_root.as_ref() {
        Some(dev_assets_root) => {
            let public_assets = state.public_root.join("assets");
            // One boot-time line per offending file (none when the dir is
            // missing). Plain stderr: the `zfb` binary installs no tracing
            // subscriber, so a `tracing::warn!` would never reach the user.
            for reserved in crate::assets_containment::reserved_public_asset_files(&public_assets) {
                let rel = reserved.to_string_lossy().replace('\\', "/");
                eprintln!(
                    "zfb dev: warning: {} is not served at {prefix}/assets/{rel} — \
                     the name is reserved for zfb's generated assets; rename the file",
                    public_assets.join(&reserved).display(),
                );
            }
            let mut roots = vec![
                (dev_assets_root.join("assets"), RootPolicy::Generated),
                (public_assets, RootPolicy::Public),
            ];
            if state.dev_dist_seed {
                roots.push((dist_assets, RootPolicy::Generated));
            }
            ContainedAssetsService::layered(roots)
        }
        None => ContainedAssetsService::new(dist_assets),
    };

    let livereload_path = format!("{prefix}/__zfb/livereload.js");
    let sse_path = format!("{prefix}/__zfb/reload");
    let ws_path = format!("{prefix}/__zfb/reload/ws");
    let ready_path = format!("{prefix}/__zfb/ready");
    let assets_mount = format!("{prefix}/assets");
    let root_path = format!("{prefix}/");
    let wild_path = format!("{prefix}/{{*path}}");

    // Live-reload script, WebSocket, and SSE tooling stream are Dev-only. In Preview/Embed modes
    // these endpoints stay unmounted so an embedder doesn't accidentally
    // expose dev-server infrastructure on a production-shaped server.
    // The HTML body never injects the script in those modes either —
    // see [`page_response_bytes`] for the response-shaping side of the
    // gate.
    let is_dev = matches!(state.mode, crate::ServerMode::Dev);

    let mut router = Router::new();
    if is_dev {
        router = router
            .route(&livereload_path, get(livereload_js))
            .route(&sse_path, get(sse_handler))
            .route(&ws_path, any(websocket_handler))
            .route(&ready_path, get(dev_ready));
    }
    router
        .nest_service(&assets_mount, assets_service)
        // `any` (vs `get`) on the page-renderer mounts so user-registered
        // devMiddleware handlers can serve every HTTP method (zfb#230).
        // `serve_page` enforces GET/HEAD-only for the page-cache fallback
        // when no plugin claims the URL.
        .route(&root_path, any(page_root))
        .route(&wild_path, any(page_handler))
        .with_state(state)
}

/// Clone the current Dev publication state from the shared handle, if any.
///
/// The page response shaper derives both its islands URL and its readiness
/// headers from this one clone. That keeps a response from publishing a URL
/// from one generation alongside metadata from another generation if a
/// watcher tick arrives while the response is being assembled. A poisoned
/// lock (writer panicked) is recovered into a non-poisoned guard rather than
/// re-panicking, matching the existing islands/CSS readers.
fn current_publication_state(
    handle: Option<&crate::IslandsBundleUrl>,
) -> Option<crate::DevPublicationState> {
    let arc = handle?;
    let guard = arc.read().unwrap_or_else(|p| {
        tracing::warn!(
            site = "AppState.islands_bundle_url",
            "rwlock poisoned, recovered"
        );
        p.into_inner()
    });
    Some(guard.clone())
}

/// Read the current dev-mode CSS bundle URL from the shared state
/// handle, if any. Mirrors [`current_publication_state`] for CSS.
/// Returns the locked string by clone so the caller can hold the result
/// across the response build without keeping the read lock alive. A
/// poisoned lock is recovered rather than re-panicking.
fn current_css_bundle_url(handle: &Option<crate::CssBundleUrl>) -> Option<String> {
    let arc = handle.as_ref()?;
    let guard = arc.read().unwrap_or_else(|p| {
        tracing::warn!(
            site = "AppState.css_bundle_url",
            "rwlock poisoned, recovered"
        );
        p.into_inner()
    });
    guard.clone()
}

#[derive(Debug, Serialize)]
struct DevReadyAsset {
    status: &'static str,
    urls: Vec<String>,
}

#[derive(Debug, Serialize)]
struct DevReadyExclusions {
    dist_root_boot_lazy_seed: &'static str,
    stale_dev_pages_html_across_restart: &'static str,
    public_html_and_user_authored_scripts: &'static str,
    deferred_islands_companions_and_chunks: &'static str,
}

#[derive(Debug, Serialize)]
struct DevReadyResponse {
    generation: u64,
    ready: bool,
    islands: DevReadyAsset,
    client_scripts: DevReadyAsset,
    documents: &'static str,
    exclusions: DevReadyExclusions,
}

fn ready_asset(slot: &crate::AssetSlot) -> DevReadyAsset {
    match slot {
        crate::AssetSlot::NotExpected => DevReadyAsset {
            status: "not_expected",
            urls: Vec::new(),
        },
        crate::AssetSlot::Pending => DevReadyAsset {
            status: "pending",
            urls: Vec::new(),
        },
        crate::AssetSlot::Published { urls } => DevReadyAsset {
            status: "published",
            urls: urls.clone(),
        },
    }
}

fn publication_is_ready(state: &crate::DevPublicationState) -> bool {
    state.is_ready()
}

/// Add the generation/readiness pair to one Dev HTML response.
///
/// Callers own the Dev + HTML gate and pass a snapshot captured at their
/// final response-shaping boundary. Keeping the snapshot outside this helper
/// lets normal pages use the exact same clone for islands selection, while
/// framework-generated HTML errors can publish the same metadata without
/// changing their established body or cache behavior.
fn apply_dev_publication_headers(
    response: &mut Response,
    publication_state: Option<&crate::DevPublicationState>,
) {
    let fallback_publication = crate::DevPublicationState::pending();
    let publication = publication_state.unwrap_or(&fallback_publication);
    let generation = HeaderValue::from_str(&publication.generation.to_string())
        .expect("u64 generation is always a valid header value");
    let ready = if publication_is_ready(publication) {
        HeaderValue::from_static("true")
    } else {
        HeaderValue::from_static("false")
    };
    response.headers_mut().insert(
        header::HeaderName::from_static("x-zfb-dev-generation"),
        generation,
    );
    response
        .headers_mut()
        .insert(header::HeaderName::from_static("x-zfb-dev-ready"), ready);
}

/// Apply readiness metadata to an HTML response that bypassed
/// [`page_response_bytes`] (plugin middleware or an embed handler).
///
/// These responses do not participate in framework head-asset injection, so
/// taking one final snapshot after the handler returns is the document-specific
/// publication boundary. Ordinary pages must continue to use their earlier
/// shared snapshot instead of calling this helper a second time. Raw plugin and
/// embed responses have their untrusted copies of these reserved headers
/// stripped at dispatch time, so only an ordinary page can arrive with a pair.
fn apply_dev_publication_headers_if_html(
    response: &mut Response,
    mode: crate::ServerMode,
    publication_handle: Option<&crate::IslandsBundleUrl>,
) {
    if !matches!(mode, crate::ServerMode::Dev) {
        return;
    }
    let has_pair = response.headers().contains_key("x-zfb-dev-generation")
        && response.headers().contains_key("x-zfb-dev-ready");
    if has_pair {
        return;
    }
    let is_html = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/html"));
    if !is_html {
        return;
    }
    let publication = current_publication_state(publication_handle);
    apply_dev_publication_headers(response, publication.as_ref());
}

#[derive(Clone)]
struct DevPublicationHeaderLayerState {
    mode: crate::ServerMode,
    publication_handle: Option<crate::IslandsBundleUrl>,
}

async fn annotate_dev_html_publication_headers(
    State(state): State<DevPublicationHeaderLayerState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let mut response = next.run(request).await;
    apply_dev_publication_headers_if_html(
        &mut response,
        state.mode,
        state.publication_handle.as_ref(),
    );
    response
}

fn ready_documents(slot: crate::DocumentSlot) -> &'static str {
    match slot {
        crate::DocumentSlot::Pending => "pending",
        crate::DocumentSlot::Published => "published",
        crate::DocumentSlot::ReadyOnRequest => "ready_on_request",
        crate::DocumentSlot::NotExpected => "not_expected",
    }
}

/// Handler for the Dev-only readiness endpoint. The complete JSON body is
/// built from the same one-lock snapshot used by page response headers and
/// islands injection. Preview and Embed never mount this handler.
async fn dev_ready(State(state): State<AppState>) -> Response {
    let publication = current_publication_state(state.islands_bundle_url.as_ref())
        .unwrap_or_else(crate::DevPublicationState::pending);
    let body = DevReadyResponse {
        generation: publication.generation,
        ready: publication_is_ready(&publication),
        islands: ready_asset(&publication.islands),
        client_scripts: ready_asset(&publication.client_scripts),
        documents: ready_documents(publication.documents),
        exclusions: DevReadyExclusions {
            dist_root_boot_lazy_seed:
                "dist_root boot-lazy seed bytes from a past zfb build are excluded from asset readiness",
            stale_dev_pages_html_across_restart:
                "stale .zfb-build/dev-pages HTML surviving a dev restart is excluded from asset readiness",
            public_html_and_user_authored_scripts:
                "public/*.html and user-authored <script> tags are excluded from framework-owned asset readiness",
            deferred_islands_companions_and_chunks:
                "deferred islands-chunk-* companions/chunks are excluded from this readiness signal",
        },
    };
    let mut response = axum::Json(body).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// Build the dev 404 served when a request lands outside the configured
/// `base` prefix. Mirrors [`DEV_404_BODY`] but appends a one-line hint
/// pointing at the prefix so the developer notices the typo / forgotten
/// base instead of staring at a blank "page not in cache" body.
///
/// The hint is HTML-escaped — `prefix` and `path` come from request data and
/// could otherwise smuggle markup into the response. The publication state
/// supplies readiness metadata, while this static body deliberately disables
/// islands head injection.
fn unprefixed_404_response(
    prefix: &str,
    path: &str,
    mode: crate::ServerMode,
    publication_handle: Option<&crate::IslandsBundleUrl>,
) -> Response {
    let body = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>zfb dev — 404 (base mismatch)</title></head><body><h1>404 — outside configured base</h1><p>This dev server is mounted under <code>{}</code> (from <code>base</code> in <code>zfb.config.ts</code>). The path <code>{}</code> is not under that prefix. Try <a href=\"{}/\">{}/</a> instead.</p></body></html>",
        escape_html(prefix),
        escape_html(path),
        escape_html(prefix),
        escape_html(prefix),
    );
    page_response_bytes(
        StatusCode::NOT_FOUND,
        body.into_bytes(),
        "text/html; charset=utf-8",
        // Inject the live-reload script with the prefix so the
        // 404 page silently upgrades when the developer fixes the URL
        // and the matching page becomes reachable. `page_response_bytes`
        // will silently drop the injection when `mode != Dev`.
        true,
        prefix,
        // Static 404 body — its `href="{prefix}/"` already ends in `/`,
        // so the trailing-slash post-process is a no-op either way.
        false,
        mode,
        false,
        publication_handle,
        // Same reasoning as islands: no AppState in scope, pass None.
        None,
    )
}

/// Handler for `GET /__zfb/livereload.js`. Returns the bundled JS with
/// `Cache-Control: no-store` so dev tabs always refetch the latest
/// build of the script when reloaded.
pub async fn livereload_js() -> impl IntoResponse {
    let body = include_str!("livereload.js");
    (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/javascript; charset=utf-8"),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        body,
    )
}

/// Handler for `GET /__zfb/reload`. Opens an SSE stream for this
/// connection.
pub async fn sse_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(forbidden) = reload_origin_gate(&state, &headers) {
        return forbidden;
    }
    sse_response(&state.broadcast, &state.dev_errors).into_response()
}

/// The live-reload channels carry rebuild errors with source excerpts and
/// paths (cli-4). A WebSocket is not subject to CORS, so a page on another
/// site could open one: a present `Origin` must be allowed. A missing one is
/// a same-origin `EventSource` or local tooling, which the Host check
/// already covers.
fn reload_origin_gate(state: &AppState, headers: &HeaderMap) -> Option<Response> {
    let validation = &state.host_validation;
    if !validation.is_enforced() {
        return None;
    }
    let value = headers.get(header::ORIGIN)?;
    match value.to_str() {
        Ok(origin) if origin_is_request_host(origin, headers) => None,
        Ok(origin) if validation.origin_allowed(origin) => None,
        shown => Some(crate::host_validation::origin_forbidden_response(
            shown.unwrap_or("<non-ASCII>"),
            validation.mode(),
        )),
    }
}

/// A page loaded from the address the request went to (the LAN URL that
/// `zfb dev --host 0.0.0.0` prints) is same-origin: a WebSocket sends an
/// Origin even then, and `origin_allowed` refuses IP literals (#1770). The
/// Host layer has already refused a rebinding name.
fn origin_is_request_host(origin: &str, headers: &HeaderMap) -> bool {
    let Some(host) = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    let Some((_, rest)) = origin.trim().split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    !authority.is_empty() && authority.eq_ignore_ascii_case(host.trim())
}

/// Browser live reload uses a WebSocket so tabs do not exhaust the HTTP/1.1
/// connection pool. Subscribe before upgrading so no event is lost in between.
pub async fn websocket_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ws: Result<
        axum::extract::ws::WebSocketUpgrade,
        axum::extract::ws::rejection::WebSocketUpgradeRejection,
    >,
) -> Response {
    // The Origin check comes before the upgrade is even looked at.
    if let Some(forbidden) = reload_origin_gate(&state, &headers) {
        return forbidden;
    }
    let ws = match ws {
        Ok(ws) => ws,
        Err(rejection) => return rejection.into_response(),
    };
    let rx = state.broadcast.subscribe();
    let first = state.dev_errors.current();
    ws.max_message_size(4096)
        .max_frame_size(4096)
        .on_upgrade(move |socket| websocket_session(socket, rx, first))
        .into_response()
}

/// Handler for `/` — serve the root page or dispatch to a plugin
/// dev-middleware that claims the root prefix. Accepts every HTTP
/// method (see [`build_router`] for the method policy); GET/HEAD
/// fall through to the page cache, other methods 405 unless a plugin
/// handles them.
pub async fn page_root(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    uri: Uri,
    extensions: Extensions,
    body: Bytes,
) -> Response {
    serve_page(&state, "/", &uri, method, headers, extensions, body).await
}

/// Handler for `/*path` — serve any other rendered page or dispatch
/// to a plugin dev-middleware. See [`page_root`] for the method
/// policy.
pub async fn page_handler(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<String>,
    method: Method,
    headers: HeaderMap,
    uri: Uri,
    extensions: Extensions,
    body: Bytes,
) -> Response {
    serve_page(&state, &path, &uri, method, headers, extensions, body).await
}

async fn serve_page(
    state: &AppState,
    raw_path: &str,
    uri: &Uri,
    method: Method,
    headers: HeaderMap,
    extensions: Extensions,
    body: Bytes,
) -> Response {
    // Strip any leading slash from the captured wildcard so we can
    // build canonical lookup keys ourselves.
    let trimmed = raw_path.trim_start_matches('/');
    // Mount-prefix-aware livereload injection (issue #229). The
    // `<script src>` we splice into HTML responses must point at the
    // prefixed URL the dev server actually serves the JS at, otherwise
    // the browser would request `/__zfb/livereload.js` (unprefixed) and
    // hit the dev 404. Empty when no `base` is configured.
    let lr_prefix = state.base_prefix.as_deref().unwrap_or("");
    // The page-cache fallback below only handles GET/HEAD. Track this
    // so a non-GET request that does not match any plugin (or hits a
    // plugin that returns Passthrough) is rejected with `405 Allow:
    // GET, HEAD` instead of falling through to the cache logic.
    let is_get_like = matches!(method, Method::GET | Method::HEAD);

    // Sub 3 / #108 — plugin dev-middleware takes priority over the
    // page cache so a plugin can override a URL that also has a
    // `pages/foo.tsx`. Handlers may signal "passthrough" if they
    // decide not to handle the request, in which case we fall back
    // to the cache lookup below. Forward the full request URI
    // (including query string) so the plugin can implement
    // `?since=<timestamp>` etc.
    //
    // Issue #230: every HTTP method (including POST/PUT/DELETE/PATCH)
    // is forwarded; the plugin handler decides whether to accept or
    // reject the method. Built-in routes (`/__zfb/...`, `/assets/*`)
    // are unaffected — those are routed by axum directly and stay
    // GET-only. The `public/` on-disk fallback further down only
    // runs on the GET/HEAD path, so `POST /favicon.ico` still 405s.
    //
    // Issue #229 contract: plugins register UNPREFIXED paths
    // (`ctx.register("/api/echo")`); the dev server registers the
    // route at `<base_prefix>/api/echo` but strips the prefix before
    // invoking the handler. `trimmed` already drops the prefix because
    // the route pattern includes it (the wild `{*path}` only captures
    // what comes after); for `uri.path_and_query()` we strip the
    // prefix manually so the plugin sees the unprefixed URL.
    if let Some(set) = state.plugins.as_ref() {
        let path_only = format!("/{trimmed}");
        if let Some(reg) = set.find_match(&path_only) {
            // Issue #931: cross-origin non-GET requests must not reach
            // plugin handlers when the server is LAN-exposed.
            if let Some(resp) = origin_rejection(state, &method, &headers) {
                return resp;
            }
            // Path + optional query, with the dev server's mount
            // prefix stripped so the plugin handler sees the URL
            // shape it registered. The seam owns the wire-shape
            // conversion of headers/body, so we hand it the raw axum
            // pieces (issue #1544).
            let full = strip_prefix_from_full_uri(uri, state.base_prefix.as_deref())
                .unwrap_or_else(|| path_only.clone());
            match dispatch_plugin(set, reg, &full, &method, &headers, &body, state.mode).await {
                PluginDispatchAttempt::Responded(resp) => return resp,
                PluginDispatchAttempt::Passthrough => {}
                PluginDispatchAttempt::Errored(resp) => return resp,
            }
        }
    }

    // Issue #1546 — `_redirects` (issue #1543 / epic #1541 Preview
    // Parity). Evaluated right after the dev-only plugin override
    // (which always wins locally) but ahead of every other dispatch
    // leg — embed handlers, request-time SSR, the render-on-request
    // hook, and the disk/cache waterfall — mirroring Cloudflare
    // Workers Static Assets, where `_redirects` is evaluated by the
    // assets layer before the Worker script ever sees the request.
    // GET/HEAD only: `Redirects::match_request` already no-ops for
    // other methods, gate on `is_get_like` here to skip the lock and
    // path-format work for POST/PUT/etc.
    if is_get_like {
        let redirects_path = redirects_match_path(trimmed, state.base_prefix.as_deref());
        // `/_redirects` itself must never be servable — Cloudflare
        // never exposes the control file at its own URL, and it would
        // otherwise leak through the `public_root` disk leg further
        // down (the raw source file, not a servable asset).
        if redirects_path == "/_redirects"
            || state
                .base_prefix
                .as_deref()
                .is_some_and(|prefix| redirects_path == format!("{prefix}/_redirects"))
        {
            return page_response_bytes(
                StatusCode::NOT_FOUND,
                DEV_404_BODY.as_bytes().to_vec(),
                "text/html; charset=utf-8",
                true,
                lr_prefix,
                state.trailing_slash,
                state.mode,
                true,
                state.islands_bundle_url.as_ref(),
                current_css_bundle_url(&state.css_bundle_url).as_deref(),
            );
        }
        if let Some(handle) = state.redirects.as_ref() {
            // Snapshot under a short read lock, same discipline as
            // `ssr_routes` / `render_on_request_hook` — released before
            // any I/O so the watcher's reload is never blocked by an
            // in-flight request.
            let snapshot: Redirects = handle.read().unwrap_or_else(|p| p.into_inner()).clone();
            if let Some(outcome) = snapshot.match_request(
                redirects_raw_path(uri, &redirects_path),
                uri.query(),
                method.as_str(),
            ) {
                match outcome {
                    RedirectOutcome::Redirect { status, location } => {
                        return redirect_response(status, &location);
                    }
                    RedirectOutcome::Rewrite { target } => {
                        // No-chaining contract (see the `redirects` module
                        // docs): resolve the target through the exact same
                        // waterfall a normal request would eventually
                        // reach, never re-consulting plugins, embed
                        // handlers, SSR, the hook, or the rule set again.
                        let target_trimmed = waterfall_trimmed_for_rewrite_target(
                            &target,
                            state.base_prefix.as_deref(),
                        );
                        return serve_from_waterfall(
                            state,
                            &target_trimmed,
                            lr_prefix,
                            WaterfallEntry::RewriteTarget,
                        )
                        .await;
                    }
                }
            }
        }
    }

    // Issue #372 — Rust-side handlers registered through the embed API
    // (`ServerBuilder::with_ssr_handler`). Dispatched after plugin
    // dev-middleware (plugins always win) but before request-time SSR,
    // so a Rust handler claiming a path that also has a JS
    // runtime-rendered page short-circuits the JS dispatch. The handler
    // signature is HTTP-shaped and domain-agnostic — see
    // [`crate::embed_handlers`] for the dispatch contract.
    if let Some(set) = state.embed_handlers.as_ref() {
        let path_only = format!("/{trimmed}");
        if let Some((handler, params)) = set.find_match(&path_only) {
            // Issue #931: same Origin gate as the plugin leg above.
            if let Some(resp) = origin_rejection(state, &method, &headers) {
                return resp;
            }
            return dispatch_embed_handler(
                handler,
                params,
                uri,
                &method,
                &headers,
                &extensions,
                body.clone(),
                state.base_prefix.as_deref(),
                state.mode,
                state.islands_bundle_url.as_ref(),
            )
            .await;
        }
    }

    // Match the built Worker's asset probe for GET/HEAD. Only current
    // concrete outputs can bypass SSR; a prior build's dist files cannot.
    // Other methods can reach the matching SSR handler directly.
    //
    // Issue #807: `ssr_routes` is now a live handle (`Arc<RwLock<...>>`).
    // Read a snapshot of the current route set under a short-lived read
    // lock — the lock is released before any I/O so the writer (per-tick
    // reload) is never blocked by in-flight requests.
    if let Some(handle) = state.ssr_routes.as_ref() {
        let set_snapshot: Option<crate::ssr::SsrRouteSet> =
            handle.read().unwrap_or_else(|p| p.into_inner()).clone();
        if let Some(set) = set_snapshot {
            let path_only = format!("/{trimmed}");
            let raw_path = strip_prefix_from_full_uri(uri, state.base_prefix.as_deref())
                .map(|pq| pq.split_once('?').map(|(p, _)| p.to_string()).unwrap_or(pq));
            let raw_path = raw_path.as_deref().unwrap_or(&path_only);
            let admission = ssr_admission_path(&path_only, raw_path, state.trailing_slash);
            let probe_static = is_get_like
                && is_safe_url_path(trimmed)
                && !raw_path.contains("//")
                && !raw_path
                    .as_bytes()
                    .windows(3)
                    .any(|part| part.eq_ignore_ascii_case(b"%2f"));
            // Retain plugin/embed precedence when admitting a slash URL
            // by a different key than the earlier dispatch steps used.
            let alias_claimed = admission != path_only
                && (state
                    .plugins
                    .as_ref()
                    .is_some_and(|p| p.find_match(admission).is_some())
                    || state
                        .embed_handlers
                        .as_ref()
                        .is_some_and(|e| e.find_match(admission).is_some()));
            if !alias_claimed
                && set.find_match(admission).is_some()
                && !(probe_static
                    && (set.owns_prerendered_output(&path_only)
                        || owns_injected_prerendered_url(state, raw_path).await))
            {
                if probe_static {
                    if let Some(response) = serve_public_file(state, trimmed, lr_prefix).await {
                        return response;
                    }
                }
                // Issue #931: same Origin gate as the plugin leg above.
                if let Some(resp) = origin_rejection(state, &method, &headers) {
                    return resp;
                }
                // Strip the dev server's mount prefix from the URL before
                // dispatching so the SSR handler sees the same shape
                // Cloudflare delivers in production. Without this fix a
                // request to `/<base>/dynamic?x=1` would reach the V8 host
                // as `/<base>/dynamic?x=1`, diverging from prod where the
                // adapter serves the route at `/dynamic?x=1`.
                let full = strip_prefix_from_full_uri(uri, state.base_prefix.as_deref())
                    .unwrap_or_else(|| path_only.clone());
                return dispatch_ssr(
                    &set,
                    &full,
                    &method,
                    &headers,
                    &body,
                    lr_prefix,
                    state.trailing_slash,
                    state.mode,
                    state.islands_bundle_url.as_ref(),
                    current_css_bundle_url(&state.css_bundle_url).as_deref(),
                )
                .await;
            }
        }
    }

    // No plugin handled this request. The dev page-cache fallback is
    // GET/HEAD-only — anything else 405s here so a misrouted POST does
    // not silently get treated as a page lookup.
    if !is_get_like {
        return method_not_allowed_get_head();
    }

    // Issue #1020 — render-on-request hook. Dev + GET/HEAD only (gated
    // above). The hook makes `html_root` fresh as a side effect; after
    // it returns the request falls through to the existing
    // PageCache → html_root → public_root → dist_root (Dev boot-lazy
    // seed) waterfall unchanged.
    //
    // Threading discipline mirrors the SSR leg (routes.rs:867-874):
    // snapshot the inner `Arc` under a short read lock, release the lock
    // before `await`ing so a concurrent session reload is never blocked
    // by an in-flight render.
    //
    // Error containment: the hook is spawned as a separate task so that
    // a panic in the hook is caught by tokio and surfaced as a `JoinError`
    // rather than unwinding the request handler. The handler logs the
    // error and falls through to the existing disk/cache legs — the
    // contract is best-effort: the hook either makes the disk fresh or
    // does not, and the server serves whatever is there.
    if matches!(state.mode, crate::ServerMode::Dev) {
        if let Some(handle) = state.render_on_request_hook.as_ref() {
            let hook_snapshot: Option<std::sync::Arc<dyn crate::render_hook::RenderOnRequestHook>> =
                handle.read().unwrap_or_else(|p| p.into_inner()).clone();
            if let Some(hook) = hook_snapshot {
                // Use the prefix-stripped path so the hook sees the same
                // URL shape the production adapter delivers (`/blog/hello`,
                // not `/<base>/blog/hello`).
                let url_path = strip_prefix_from_full_uri(uri, state.base_prefix.as_deref())
                    .map(|s| {
                        // strip_prefix_from_full_uri returns path-and-query;
                        // drop the query string for the hook.
                        s.split_once('?').map(|(p, _)| p.to_string()).unwrap_or(s)
                    })
                    .unwrap_or_else(|| format!("/{trimmed}"));
                // Use catch_unwind instead of tokio::spawn to contain
                // panics in the hook without the per-request task-spawn
                // overhead.  FutureExt::catch_unwind wraps the async
                // call; AssertUnwindSafe is correct here because we
                // never use `hook` again after a panic — this is a
                // fire-and-forget best-effort call.
                use futures_util::FutureExt as _;
                let result = std::panic::AssertUnwindSafe(hook.render_if_stale(&url_path))
                    .catch_unwind()
                    .await;
                if let Ok(Some(failure)) = &result {
                    return dev_render_error_response(state, &failure.message, lr_prefix);
                }
                if let Err(e) = result {
                    let msg = if let Some(s) = e.downcast_ref::<&str>() {
                        (*s).to_string()
                    } else if let Some(s) = e.downcast_ref::<String>() {
                        s.clone()
                    } else {
                        "(non-string panic payload)".to_string()
                    };
                    tracing::warn!(
                        url_path = %trimmed,
                        error = %msg,
                        "render-on-request hook panicked (continuing with fallback legs)",
                    );
                }
            }
        }
    }

    let response = serve_from_waterfall(state, trimmed, lr_prefix, WaterfallEntry::Request).await;
    if is_missing_page_navigation(&response, &headers) {
        if let Some(page) = project_404_page(state, lr_prefix).await {
            return page;
        }
    }
    response
}

/// A browser navigation to a URL the live route table does not know: the
/// project's own 404 page answers it, as `zfb preview` does. Asset misses
/// (images, scripts) keep the cheap dev 404 so they never queue a render.
fn is_missing_page_navigation(response: &Response, headers: &HeaderMap) -> bool {
    response.status() == StatusCode::NOT_FOUND
        && response
            .headers()
            .get(crate::dev_404_diagnostics::DEV_404_REASON_HEADER)
            .is_some_and(|reason| {
                reason == crate::dev_404_diagnostics::DevRouteDiagnosis::NotInRouteTable.reason()
            })
        && headers
            .get(header::ACCEPT)
            .and_then(|accept| accept.to_str().ok())
            .is_some_and(|accept| accept.contains("text/html"))
}

/// Render and serve the project's `/404` page with status 404, or `None`
/// when the project has none. It renders on demand like any lazy page, and
/// a render failure is answered like any page's (HTTP 500 with the error).
/// Served as a rewrite target, so a miss there never comes back here.
async fn project_404_page(state: &AppState, lr_prefix: &str) -> Option<Response> {
    const NOT_FOUND_URL: &str = "/404";
    if let Some(handle) = state.render_on_request_hook.as_ref() {
        let hook = handle.read().unwrap_or_else(|p| p.into_inner()).clone();
        if let Some(hook) = hook {
            use futures_util::FutureExt as _;
            let result = std::panic::AssertUnwindSafe(hook.render_if_stale(NOT_FOUND_URL))
                .catch_unwind()
                .await;
            match result {
                Ok(None) => {}
                Ok(Some(failure)) => {
                    return Some(dev_render_error_response(
                        state,
                        &failure.message,
                        lr_prefix,
                    ));
                }
                Err(_) => return None,
            }
        }
    }
    // The renderer writes `pages/404.*` to `404.html`, not `404/index.html`
    // (the error-page convention `zfb preview` serves), so look there too.
    let mut found = None;
    for target in ["404", "404.html"] {
        let page =
            serve_from_waterfall(state, target, lr_prefix, WaterfallEntry::RewriteTarget).await;
        let is_html = page
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.to_ascii_lowercase().starts_with("text/html"));
        if page.status() == StatusCode::OK && is_html {
            found = Some(page);
            break;
        }
    }
    let mut page = found?;
    *page.status_mut() = StatusCode::NOT_FOUND;
    page.headers_mut().insert(
        crate::dev_404_diagnostics::DEV_404_REASON_HEADER,
        HeaderValue::from_static(
            crate::dev_404_diagnostics::DevRouteDiagnosis::NotInRouteTable.reason(),
        ),
    );
    Some(page)
}

/// HTTP 500 for a page whose render failed, with the escaped error and the
/// live-reload script, so the tab reloads once a rebuild fixes it.
///
/// Public for `zfb dev`'s request-time (SSR) dispatcher, which answers a
/// failed render with the same page (cli-4); the router injects the
/// live-reload script into it like into any dev HTML response.
pub fn dev_render_error_page(message: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <title>zfb dev — render error</title></head><body data-zfb-dev-render-error>\
         <h1>500 — this page failed to render</h1>\
         <pre>{}</pre><p>Fix the error and save; this page reloads.</p></body></html>",
        escape_html(message)
    )
}

fn dev_render_error_response(state: &AppState, message: &str, lr_prefix: &str) -> Response {
    page_response_bytes(
        StatusCode::INTERNAL_SERVER_ERROR,
        dev_render_error_page(message).into_bytes(),
        "text/html; charset=utf-8",
        true,
        lr_prefix,
        state.trailing_slash,
        state.mode,
        true,
        state.islands_bundle_url.as_ref(),
        current_css_bundle_url(&state.css_bundle_url).as_deref(),
    )
}

/// Page-cache / on-disk waterfall: `PageCache` → `html_root` →
/// `public_root` → `dist_root` (Dev boot-lazy seed) → dev 404.
///
/// Split out of `serve_page` (issue #1546) so a `_redirects` `200`
/// rewrite can resolve its target through the exact same waterfall a
/// normal request for that path would eventually reach — without
/// re-running plugin dev-middleware, embed handlers, SSR dispatch, or
/// the render-on-request hook. This mirrors both the `_redirects`
/// "resolve once, no chaining" contract (see the `redirects` module
/// docs) and Cloudflare's real Workers Static Assets layer, which
/// never hands a rewritten request back to the Worker either.
///
/// `trimmed` is the lookup path WITHOUT a leading slash — either the
/// original request's `trimmed` (the common case) or a `_redirects`
/// rewrite target's trimmed form.
/// How a URL reached [`serve_from_waterfall`]. A `_redirects` 200 rewrite
/// resolves its target, so a route diagnosis of that target would describe
/// a different URL than the one the browser shows; its miss stays the plain
/// dev 404 (issue #4783).
#[derive(Clone, Copy, PartialEq, Eq)]
enum WaterfallEntry {
    Request,
    RewriteTarget,
}

async fn serve_from_waterfall(
    state: &AppState,
    trimmed: &str,
    lr_prefix: &str,
    entry: WaterfallEntry,
) -> Response {
    // Boundary re-canonicalization (issue #1768): `trimmed` is the axum-decoded
    // request path, but the page cache keys on the encoded canonical
    // `url_path`. Encode per component so the lookup matches. The rendered
    // output dirs (`html_root`, `dist_root`) and `public/` hold decoded
    // filesystem names (#5154), so the disk legs read `trimmed` directly.
    let canonical = canonical_encode_path(trimmed);
    let candidates = lookup_keys(&canonical);
    for key in &candidates {
        if let Some(entry) = state.pages.get(key).await {
            // Pick the Content-Type per the precedence rule:
            //   override on the cache entry > URL extension default
            //   > text/html. The cache key wins over `raw_path`
            //   because the matched key reflects what the renderer
            //   actually emitted (e.g. `/sitemap.xml`).
            let content_type = resolve_content_type(&entry, key);
            let is_html = content_type.to_ascii_lowercase().starts_with("text/html");
            return page_response_bytes(
                StatusCode::OK,
                entry.body,
                &content_type,
                is_html,
                lr_prefix,
                state.trailing_slash,
                state.mode,
                true,
                state.islands_bundle_url.as_ref(),
                current_css_bundle_url(&state.css_bundle_url).as_deref(),
            );
        }
    }

    // #255 / epic #1228 (S3 #1231) — plugin-injected synthetic routes.
    // The render-on-request hook above (the dev lazy render adapter) is
    // what actually renders an injected route: a STATIC injected route is
    // seeded into the dev route universe so `lookup_by_url` hits and the
    // adapter renders it into `html_root` BEFORE this point, and the
    // `read_from_dist(html_root, …)` leg just below then serves the fresh
    // bytes (the dynamic request-time fallback is the S4 follow-up, added
    // in the adapter — never here, to keep the renderer-mutex → exclusion
    // -lock ordering single-owned). So this block no longer renders or
    // implies a pending integration; it stays a pure best-effort
    // DIAGNOSTIC: reaching it with a matched injected pattern means the
    // hook ran but produced no servable file (a render failure the hook
    // already logged, or the renderer being disabled), and we are about to
    // fall through to the dist/public legs (typically a 404). Logged at
    // debug so it never adds noise on the happy path.
    let path_for_inject = format!("/{trimmed}");
    if let Some(set) = state.injected_routes.as_ref() {
        if let Some(rec) = set.find_match(&path_for_inject) {
            // Same tracing target the dev middleware uses so plugin
            // diagnostics cluster together in dev output.
            tracing::debug!(
                target: "zfb_plugin",
                plugin = %rec.plugin,
                pattern = %rec.pattern,
                entrypoint = %rec.entrypoint.display(),
                url = %path_for_inject,
                "injectRoute matched but no rendered output was found before the disk legs \
                 (render failed or renderer disabled); falling through",
            );
        }
    }

    // In-memory cache miss: fall back to reading rendered HTML from
    // disk. Today the dev pipeline doesn't actively populate
    // `state.pages` for HTML — the dev server serves nearly every page
    // via this disk path, with the renderer writing to `html_root` on
    // every watcher tick. Issue #534: `html_root` is a separate
    // directory from `dist_root` so dev's writes never overwrite the
    // production output. For preview / embed callers `html_root` and
    // `dist_root` point at the same directory, so behaviour is
    // unchanged there.
    if let Some(bytes) = read_from_dist(
        &state.html_root,
        trimmed,
        state.canonical_html_root.as_deref(),
    )
    .await
    {
        // Mirror the cached-path content-type derivation. Hardcoding
        // `text/html` here used to splice a livereload `<script>` tag
        // into XML feeds (`/sitemap.xml`, `/atom.xml`) and serve them
        // with the wrong Content-Type whenever the in-memory cache was
        // cold — breaking feed readers and XML parsers.
        let basename = trimmed.rsplit('/').next().unwrap_or(trimmed);
        let ext = basename.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
        let content_type = if ext.is_empty() {
            "text/html; charset=utf-8".to_string()
        } else {
            content_type_for_extension(ext)
        };
        let is_html = content_type.to_ascii_lowercase().starts_with("text/html");
        return page_response_bytes(
            StatusCode::OK,
            bytes,
            &content_type,
            is_html,
            lr_prefix,
            state.trailing_slash,
            state.mode,
            true,
            state.islands_bundle_url.as_ref(),
            current_css_bundle_url(&state.css_bundle_url).as_deref(),
        );
    }

    // Final on-disk fallback: project `public/` directory. The
    // production build copies `public/*` straight into `dist/` (see
    // `crates/zfb/src/commands/build.rs::copy_public_dir`), so files
    // there must also appear at the site root in dev — otherwise
    // `<img src="/logo.svg">` referencing `public/logo.svg` 404s in
    // dev but works after `zfb build`, which is the bug this lookup
    // is designed to prevent. Page cache and dist take precedence
    // (above), so a same-named `pages/foo.tsx` route always wins over
    // `public/foo`.
    if let Some(response) = serve_public_file(state, trimmed, lr_prefix).await {
        return response;
    }
    // Issue #5109: `copy_public_dir` copies `public/<dir>/index.html` to
    // `dist/<dir>/index.html`, which build and preview serve at `/<dir>/`.
    // Probe the same directory index in `public/`, still before the
    // `dist_root` seed below so a past build's copy never shadows it.
    let public_index = format!("{}/index.html", trimmed.trim_end_matches('/'));
    if let Some(response) =
        serve_public_file(state, public_index.trim_start_matches('/'), lr_prefix).await
    {
        return response;
    }

    // Boot-lazy prebuilt-seed fallback (issues #1057 / #1182 / #1390 —
    // restoring the pre-#534 intent). In `zfb dev` the `html_root` probe
    // above targets a dev-only scratch dir (#534), so on a cold cache —
    // before the deferred renderer publishes, or before a route's first
    // request re-renders it — every SSG route would 404 even when a prior
    // `zfb build` left a servable `dist/`. Probe that prebuilt `dist_root`
    // HERE as the before-first-render seed: it makes first-accept O(1)
    // regardless of project size (the boot-lazy contract #1057/#1182), and
    // it self-heals — `html_root` is probed FIRST, so the instant dev
    // renders a route into `html_root` the fresh dev bytes win over this
    // stale seed.
    //
    // LAST resort, AFTER `public_root` (issue #1390 review): `dist_root`
    // is the frozen output of a *past* `zfb build` and includes a copy of
    // every `public/*` file (`copy_public_dir`). Probing it BEFORE the
    // live `public_root` leg would let a stale `dist/logo.svg` permanently
    // shadow a freshly-edited `public/logo.svg` for the whole dev session
    // (public assets never re-render into `html_root`, so that shadow
    // would never self-heal). Ordering the seed last means live `public/`
    // edits always win; the seed only supplies HTML routes (never present
    // in `public/`) not yet re-rendered into `html_root` — exactly the
    // boot-lazy window it exists for.
    //
    // Gated to Dev on purpose: Preview / Embed callers set
    // `html_root == dist_root` (#534), so the `html_root` probe above
    // already covers `dist_root` for them — running this leg there would
    // be a redundant second read of the same directory. It is read-only
    // (dev never writes into `dist_root`), so #534's "dev must not clobber
    // the production build output" invariant is preserved.
    //
    // Issue #3344: skipped under a scratch dir (`dev_dist_seed == false`),
    // where `dist/` carries another build's define.
    if matches!(state.mode, crate::ServerMode::Dev) && state.dev_dist_seed {
        if let Some(bytes) = read_from_dist(
            &state.dist_root,
            trimmed,
            state.canonical_dist_root.as_deref(),
        )
        .await
        {
            // Same content-type derivation as the `html_root` leg above.
            let basename = trimmed.rsplit('/').next().unwrap_or(trimmed);
            let ext = basename.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
            let content_type = if ext.is_empty() {
                "text/html; charset=utf-8".to_string()
            } else {
                content_type_for_extension(ext)
            };
            let is_html = content_type.to_ascii_lowercase().starts_with("text/html");
            let bytes = if is_html {
                crate::inject::inject_dist_seed_notice(bytes)
            } else {
                bytes
            };
            let mut response = page_response_bytes(
                StatusCode::OK,
                bytes,
                &content_type,
                is_html,
                lr_prefix,
                state.trailing_slash,
                state.mode,
                true,
                state.islands_bundle_url.as_ref(),
                current_css_bundle_url(&state.css_bundle_url).as_deref(),
            );
            if is_html {
                response.headers_mut().insert(
                    DEV_DOCUMENT_SOURCE_HEADER,
                    HeaderValue::from_static("dist-seed"),
                );
            }
            return response;
        }
    }

    // 404 is always the dev HTML body so the page is replaced once
    // a real one lands. The live-reload script gets injected. In Dev with
    // a diagnosis provider (issue #4783) the body and a header also say
    // whether the live route table knows this URL.
    let diagnosis = match entry {
        WaterfallEntry::Request => diagnose_dev_404(state, &canonical, &path_for_inject),
        WaterfallEntry::RewriteTarget => None,
    };
    let body = match diagnosis {
        Some(diagnosis) => {
            crate::dev_404_diagnostics::dev_404_body_with_diagnosis(DEV_404_BODY, diagnosis)
                .into_bytes()
        }
        None => DEV_404_BODY.as_bytes().to_vec(),
    };
    let mut response = page_response_bytes(
        StatusCode::NOT_FOUND,
        body,
        "text/html; charset=utf-8",
        true,
        lr_prefix,
        state.trailing_slash,
        state.mode,
        true,
        state.islands_bundle_url.as_ref(),
        current_css_bundle_url(&state.css_bundle_url).as_deref(),
    );
    if let Some(diagnosis) = diagnosis {
        response.headers_mut().insert(
            crate::dev_404_diagnostics::DEV_404_REASON_HEADER,
            HeaderValue::from_static(diagnosis.reason()),
        );
    }
    response
}

/// Ask the configured provider why the waterfall missed (issue #4783).
/// `canonical` is the encoded, base-stripped lookup path without a leading
/// slash; `injected_path` is the decoded path injected patterns match.
/// A panicking provider degrades to the neutral `Unavailable`.
///
/// The provider's route table holds static injected routes but not the
/// instances of a dynamic injected pattern (`/preset-docs/[slug]`), so a
/// URL such a pattern claims is never reported as absent: the server can
/// neither confirm nor rule it out, and answers `Unavailable`.
fn diagnose_dev_404(
    state: &AppState,
    canonical: &str,
    injected_path: &str,
) -> Option<crate::dev_404_diagnostics::DevRouteDiagnosis> {
    use crate::dev_404_diagnostics::DevRouteDiagnosis;
    if !matches!(state.mode, crate::ServerMode::Dev) {
        return None;
    }
    let provider = state.dev_route_diagnostics.as_ref()?;
    let url_path = format!("/{canonical}");
    let diagnosis = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        provider.diagnose(&url_path)
    }))
    .unwrap_or(DevRouteDiagnosis::Unavailable);
    let claimed_by_injected_pattern = state
        .injected_routes
        .as_ref()
        .is_some_and(|set| set.find_match(injected_path).is_some());
    if diagnosis == DevRouteDiagnosis::NotInRouteTable && claimed_by_injected_pattern {
        return Some(DevRouteDiagnosis::Unavailable);
    }
    Some(diagnosis)
}

/// Build a redirect response for a matched `_redirects` rule
/// (issue #1546). `status` is always one of 301/302/303/307/308 —
/// [`Redirects::parse`] rejects any other value at parse time — so
/// `StatusCode::from_u16` cannot fail in practice; the fallback exists
/// purely to keep this function total.
fn redirect_response(status: u16, location: &str) -> Response {
    let status_code = StatusCode::from_u16(status).unwrap_or(StatusCode::FOUND);
    // R14 (#5278): zfb 10.1.0 sent `Location: /` for a target it could not
    // put in a header; name the rule's target instead of redirecting home.
    match HeaderValue::from_str(location) {
        Ok(value) => (status_code, [(header::LOCATION, value)]).into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("_redirects: the target {location:?} cannot be sent as a Location header"),
        )
            .into_response(),
    }
}

async fn serve_public_file(state: &AppState, trimmed: &str, lr_prefix: &str) -> Option<Response> {
    let bytes = match read_from_public(
        &state.public_root,
        trimmed,
        state.canonical_public_root.as_deref(),
    )
    .await
    {
        Some(bytes) => bytes,
        // Only a miss pays for the link walk; preview and embed keep
        // serving `public/` targets alone.
        None if state.mode == crate::ServerMode::Dev => {
            read_public_project_link(&state.public_root, trimmed).await?
        }
        None => return None,
    };
    let basename = trimmed.rsplit('/').next().unwrap_or(trimmed);
    let ext = basename.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    let content_type = if ext.is_empty() {
        "application/octet-stream".to_string()
    } else {
        content_type_for_extension(ext)
    };
    let is_html = content_type.to_ascii_lowercase().starts_with("text/html");
    // Issues #5110 and H1: a `public/` file is copied verbatim by build and
    // served verbatim by preview, so dev adds only the livereload tag — no
    // generated stylesheet or islands module, no `base` link rewrite and no
    // doctype.
    Some(shape_response_bytes(
        StatusCode::OK,
        bytes,
        &content_type,
        is_html,
        lr_prefix,
        state.trailing_slash,
        state.mode,
        false,
        state.islands_bundle_url.as_ref(),
        None,
        true,
    ))
}

async fn owns_injected_prerendered_url(state: &AppState, url: &str) -> bool {
    if !matches!(state.mode, crate::ServerMode::Dev) || state.injected_routes.is_none() {
        return false;
    }
    let hook = state
        .render_on_request_hook
        .as_ref()
        .and_then(|handle| handle.read().unwrap_or_else(|p| p.into_inner()).clone());
    let Some(hook) = hook else {
        return false;
    };
    use futures_util::FutureExt as _;
    std::panic::AssertUnwindSafe(hook.owns_injected_prerendered_url(url))
        .catch_unwind()
        .await
        .unwrap_or(false)
}

/// Reconstruct the full request path used by `_redirects` matching.
///
/// The base-prefixed dev router registers routes at `<base>/{*path}` and
/// passes only the captured, prefix-stripped path into [`serve_page`].
/// Static preview (and Workers Static Assets) match `_redirects` against
/// the full request path, so dev has to put the mount prefix back before
/// consulting the shared matcher.
fn redirects_match_path(trimmed: &str, base_prefix: Option<&str>) -> String {
    let local_path = if trimmed.is_empty() {
        "/".to_string()
    } else {
        format!("/{trimmed}")
    };
    match base_prefix {
        Some(prefix) if !prefix.is_empty() && local_path == "/" => format!("{prefix}/"),
        Some(prefix) if !prefix.is_empty() => format!("{prefix}{local_path}"),
        _ => local_path,
    }
}

/// The raw request path for `_redirects` matching (R14, #5278): the rules
/// compare raw segments so an escaped `/`, `?`, `#` or `%` in a captured
/// value stays escaped. The router hands dev a decoded path; use the URI's
/// own path when it is the same request path (it is, unless the base root
/// was requested without its trailing slash).
fn redirects_raw_path<'a>(uri: &'a Uri, decoded: &'a str) -> &'a str {
    let raw = uri.path();
    if percent_encoding::percent_decode_str(raw).decode_utf8_lossy() == decoded {
        raw
    } else {
        decoded
    }
}

/// Convert a `_redirects` 200-rewrite target into the prefix-stripped
/// path shape expected by [`serve_from_waterfall`].
///
/// Spec-form rules under a custom `base` use full-path targets such as
/// `/pj/site/rewritten/?literal=1`. Dev's waterfall, however, stores and
/// probes pages/public files without the mount prefix. Query strings are
/// not part of filesystem/page-cache lookup; preview splits them before
/// calling its static waterfall, and dev mirrors that here.
///
/// The target is an author-written config string, so it is percent-DECODED
/// here (a rewrite target cannot carry a literal space — that would break the
/// `_redirects` line's field split — so a special char in the target arrives
/// as `%3F`/`%20`). This puts it into the same DECODED contract axum's `Path`
/// extractor hands a normal request, so `serve_from_waterfall`'s single
/// re-canonicalization reproduces the encoded `url_path`/`output_path` the
/// renderer wrote (issue #1768). Without the decode the `%` would be
/// re-encoded to `%25`, missing the target route.
pub(crate) fn waterfall_trimmed_for_rewrite_target(
    target: &str,
    base_prefix: Option<&str>,
) -> String {
    let path = target
        .split_once('?')
        .map(|(path, _)| path)
        .unwrap_or(target);
    let stripped = strip_prefix_from_path(path, base_prefix).trim_start_matches('/');
    percent_encoding::percent_decode_str(stripped)
        .decode_utf8()
        .map(|s| s.into_owned())
        // Malformed percent-sequence → keep the raw form (graceful
        // degradation; it almost certainly won't match, the right answer).
        .unwrap_or_else(|_| stripped.to_string())
}

fn strip_prefix_from_path<'a>(path: &'a str, prefix: Option<&str>) -> &'a str {
    let prefix = match prefix {
        Some(p) if !p.is_empty() => p,
        _ => return path,
    };
    if !path.starts_with(prefix) {
        return path;
    }
    let rest = &path[prefix.len()..];
    if rest.is_empty() {
        return "/";
    }
    match rest.as_bytes()[0] {
        b'/' => rest,
        _ => path,
    }
}

/// Strip the dev server's mount prefix from `uri`'s path-and-query
/// shape so plugin handlers see the unprefixed URL they registered.
///
/// Returns `None` when the URI has no path-and-query component (which
/// would be very unusual — axum always populates this on incoming
/// requests). When `prefix` is `None` (no base configured) the path
/// is returned unchanged.
///
/// Path components must be a strict prefix (`/foo` followed by `/` or
/// end-of-string) — `/foobar` is NOT considered prefixed by `/foo` and
/// is returned unchanged. This mirrors the boundary semantics in the
/// build-time link rewriter (zfb#228).
fn strip_prefix_from_full_uri(uri: &Uri, prefix: Option<&str>) -> Option<String> {
    let pq = uri.path_and_query()?;
    let raw = pq.as_str();
    let prefix = match prefix {
        Some(p) if !p.is_empty() => p,
        _ => return Some(raw.to_string()),
    };
    if !raw.starts_with(prefix) {
        return Some(raw.to_string());
    }
    let rest = &raw[prefix.len()..];
    if rest.is_empty() {
        return Some("/".to_string());
    }
    let first_byte = rest.as_bytes()[0];
    if first_byte == b'/' || first_byte == b'?' || first_byte == b'#' {
        // Strict-prefix boundary: `/foo` followed by another path
        // segment, a query, or a fragment is genuinely under the
        // prefix. `/foobar` (no boundary char) is NOT.
        if first_byte == b'?' || first_byte == b'#' {
            return Some(format!("/{rest}"));
        }
        return Some(rest.to_string());
    }
    Some(raw.to_string())
}

/// SSR route-admission key for a request (#4750).
///
/// `path_only` is the decoded request path (base prefix removed) and
/// `raw_path` the same path still percent-encoded. With `trailingSlash: true`
/// an eligible URL ending in one literal `/` is admitted by its slashless form,
/// so `/live/first/` reaches the route that serves `/live/first`. Eligible means
/// not the root, not ending in `//`, and a last segment with no `.` extension.
/// The slash checks run on `raw_path`, so an encoded `%2F` is never treated as
/// the trailing slash; the extension check runs on the decoded path, so `%2E`
/// counts as a `.` exactly as the runtime's `decodeURI` sees it. Everything else, and every path when `trailing_slash` is
/// false, is returned unchanged.
///
/// Only admission uses this key. The dispatched [`SsrRequest::url_path`] keeps
/// the original URL; the runtime router applies the same rule to select the
/// route (`devTrailingSlashLookupPath` in `packages/zfb-runtime/src/router.ts`).
fn ssr_admission_path<'a>(path_only: &'a str, raw_path: &str, trailing_slash: bool) -> &'a str {
    let eligible = trailing_slash
        && raw_path.len() > 1
        && raw_path.ends_with('/')
        && !raw_path.ends_with("//")
        && path_only.len() > 1
        && path_only.ends_with('/')
        && !path_only[..path_only.len() - 1]
            .rsplit('/')
            .next()
            .is_some_and(|segment| segment.contains('.'));
    if eligible {
        &path_only[..path_only.len() - 1]
    } else {
        path_only
    }
}

/// Resolve `path` (following symlinks) and require the result to live
/// inside `root` (also symlink-resolved). Returns the canonical path on
/// success — callers MUST read the returned canonical path, not the
/// original: re-reading the original would reopen a check-then-use
/// window where a symlink swapped between check and read escapes the
/// root (TOCTOU).
///
/// Returning `None` on any canonicalize error (e.g. the file does not
/// exist yet) is intentional: callers treat a failed containment check
/// as not-found, so a missing symlink target is a safe 404.
///
/// Async (#903): this runs on every request-path disk fallback, so the
/// canonicalize syscalls go through `tokio::fs` (which offloads to the
/// blocking pool) instead of blocking the request worker directly.
///
/// Perf (#1145-3): `precomputed_canonical_root`, when `Some`, skips the
/// `tokio::fs::canonicalize(root)` syscall — the caller pre-resolves the
/// stable root once at startup and passes it in.  `None` falls back to the
/// original per-call behaviour (used in tests where root dirs may not exist).
async fn resolve_within_root(
    path: &std::path::Path,
    root: &std::path::Path,
    precomputed_canonical_root: Option<&std::path::Path>,
) -> Option<std::path::PathBuf> {
    let canonical_root = match precomputed_canonical_root {
        Some(r) => std::borrow::Cow::Borrowed(r),
        None => std::borrow::Cow::Owned(tokio::fs::canonicalize(root).await.ok()?),
    };
    let canonical_path = tokio::fs::canonicalize(path).await.ok()?;
    canonical_path
        .starts_with(canonical_root.as_ref())
        .then_some(canonical_path)
}

/// Try to read a page from the dist directory on disk.
///
/// Probes `<dist_root>/<trimmed>/index.html` and then
/// `<dist_root>/<trimmed>` (for pages served at their exact path like
/// `sitemap.xml`). Returns `None` on any read failure.
///
/// `trimmed` comes from a percent-decoded URL, so we reject any path
/// that contains `..`, NUL, backslash, or absolute components before
/// joining onto `dist_root`. Without this gate, a request like
/// `/%2e%2e/...` would let a local browser tab read files outside dist.
///
/// After joining, we also canonicalize the resolved path and verify it
/// still lives inside `dist_root` — a symlink planted inside dist that
/// points outside would otherwise be followed silently.
async fn read_from_dist(
    dist_root: &std::path::Path,
    trimmed: &str,
    canonical_root: Option<&std::path::Path>,
) -> Option<Vec<u8>> {
    if !is_safe_url_path(trimmed) {
        return None;
    }
    let candidates: [PathBuf; 2] = [
        dist_root.join(trimmed).join("index.html"),
        dist_root.join(trimmed),
    ];
    for path in &candidates {
        let Some(resolved) = resolve_within_root(path, dist_root, canonical_root).await else {
            continue;
        };
        // Read the canonical path returned by resolve_within_root, not
        // the original joined path — re-reading the original would reopen
        // the check-then-use window.  Residual race: a directory component
        // swapped for a symlink between canonicalize and open can still
        // redirect the open; this is accepted (see assets_containment.rs
        // module doc for the reference model and full rationale).
        if let Ok(bytes) = tokio::fs::read(&resolved).await {
            return Some(bytes);
        }
    }
    None
}

/// Try to read a file from the project's `public/` directory on disk.
///
/// Unlike [`read_from_dist`] this does NOT probe an `index.html`
/// candidate — `public/` is a verbatim static-file mirror, so a
/// request to `/foo` resolves to `<public_root>/foo` only. Returns
/// `None` on any read failure (including the file simply not existing).
///
/// `trimmed` comes from a percent-decoded URL, so we reject any path
/// that contains `..`, NUL, backslash, or absolute components before
/// joining onto `public_root` — same threat model as [`read_from_dist`].
/// Empty `trimmed` (a bare `/` request) is also rejected because we
/// never want to serve the directory itself.
///
/// After joining, we also canonicalize the resolved path and verify it
/// still lives inside `public_root` — a symlink planted inside public/
/// that points outside would otherwise be followed silently.
async fn read_from_public(
    public_root: &std::path::Path,
    trimmed: &str,
    canonical_root: Option<&std::path::Path>,
) -> Option<Vec<u8>> {
    if trimmed.is_empty() || !is_safe_url_path(trimmed) {
        return None;
    }
    let path = public_root.join(trimmed);
    let resolved = resolve_within_root(&path, public_root, canonical_root).await?;
    // Reject directory reads explicitly — reading a directory returns an
    // EISDIR error on Unix and would surface as a None here anyway, but
    // on Windows the behaviour is platform-dependent. Being explicit also
    // documents the intent. Checked on the canonical path the read uses.
    let is_dir = tokio::fs::metadata(&resolved)
        .await
        .map(|m| m.is_dir())
        .unwrap_or(false);
    if is_dir {
        return None;
    }
    // Read the canonical path returned by resolve_within_root, not
    // the original joined path — re-reading the original would reopen
    // the check-then-use window.  Residual race: a directory component
    // swapped for a symlink between canonicalize and open can still
    // redirect the open; this is accepted (see assets_containment.rs
    // module doc for the reference model and full rationale).
    tokio::fs::read(&resolved).await.ok()
}

/// #5311: `zfb dev` serves a file reached through a symbolic link under
/// `public/` whose target lies elsewhere in the project, as `zfb build`
/// copies it. A link out of the project, to nowhere, or into a folder zfb
/// writes is not followed and is reported once with ZB038, as in the build.
async fn read_public_project_link(public_root: &std::path::Path, trimmed: &str) -> Option<Vec<u8>> {
    if trimmed.is_empty() || !is_safe_url_path(trimmed) {
        return None;
    }
    let public_root = public_root.to_path_buf();
    let trimmed = trimmed.to_string();
    let resolved =
        tokio::task::spawn_blocking(move || resolve_public_project_link(&public_root, &trimmed))
            .await
            .ok()??;
    tokio::fs::read(&resolved).await.ok()
}

fn resolve_public_project_link(public_root: &std::path::Path, trimmed: &str) -> Option<PathBuf> {
    use zfb_types::links::{link_verdict, warn_skipped_link, LinkVerdict};
    let project_root = zfb_types::links::project_root_above(public_root)?;
    let mut path = public_root.to_path_buf();
    let mut through_link = false;
    for part in std::path::Path::new(trimmed).components() {
        path.push(part);
        let meta = std::fs::symlink_metadata(&path).ok()?;
        if meta.file_type().is_symlink() {
            through_link = true;
            let verdict = link_verdict(&path, &[project_root.as_path()]);
            if verdict != LinkVerdict::Follow {
                warn_skipped_link(&path, &verdict);
                return None;
            }
        }
    }
    if !through_link {
        return None;
    }
    let resolved = std::fs::canonicalize(&path).ok()?;
    let real_root = std::fs::canonicalize(&project_root).ok()?;
    let servable = resolved.starts_with(&real_root)
        && zfb_types::links::generated_dir_holding(&resolved).is_none()
        && resolved.is_file();
    servable.then_some(resolved)
}

/// Reject URL paths that would escape the dist root once joined.
///
/// Mirrors `commands/preview.rs::is_safe_path` in the `zfb` crate; see
/// that copy for the rationale.
/// The RFC 3986 *unreserved* set — the zfb-server mirror of
/// `zfb_render::paths`'s `SEGMENT_UNRESERVED` (issue #1767/#1768). zfb-server
/// deliberately does not depend on the (V8/SWC-heavy) `zfb-render` crate, so
/// the tiny canonical codec is duplicated here the same way `lookup_keys`
/// mirrors dev.rs's `url_index_lookup_keys`. The two MUST stay in lock-step.
const CANONICAL_UNRESERVED: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// Re-canonicalize an already-decoded request path to the encoded canonical
/// form the renderer wrote to disk (issue #1768).
///
/// Axum's `Path` extractor decodes the wildcard exactly once, so `trimmed` is
/// the raw decoded path. Rendered-output lookups (page cache, `html_root`,
/// `dist_root`) key on the encoded `url_path`/`output_path` the choke point
/// produced, so the decoded request must be re-encoded per component to match
/// — establishing `canonical_encode(decoded_request_path) == entry.url_path`.
/// Verbatim `public/` files are authored file names, not renderer output, so
/// that leg keeps using the raw decoded path instead.
///
/// Per-component encoding preserves the `/` separators; a component's own
/// bytes never introduce a new `/` because `/` itself is always encoded.
pub(crate) fn canonical_encode_path(decoded_path: &str) -> String {
    decoded_path
        .split('/')
        .map(|seg| utf8_percent_encode(seg, CANONICAL_UNRESERVED).to_string())
        .collect::<Vec<_>>()
        .join("/")
}

fn is_safe_url_path(url_path: &str) -> bool {
    let stripped = url_path.trim_start_matches('/');
    if stripped.is_empty() {
        return true;
    }
    if stripped.contains('\0') {
        return false;
    }
    let p = std::path::Path::new(stripped);
    for comp in p.components() {
        match comp {
            Component::Normal(part) => {
                if let Some(s) = part.to_str() {
                    if s.contains('\\') {
                        return false;
                    }
                }
            }
            Component::CurDir => {}
            Component::ParentDir | Component::Prefix(_) | Component::RootDir => return false,
        }
    }
    true
}

/// Dispatch one request through the SSR layer (issue #367 / Gap 1).
///
/// `path_only` is the URL path without the dev-server mount prefix —
/// the V8 host receives URLs in their CF-adapter shape, not in their
/// dev-server-mounted shape. Headers/body are forwarded verbatim so a
/// `prerender = false` page can implement non-GET endpoints exactly
/// the way it would in production.
///
/// The response is built via [`page_response_bytes`] so HTML bodies
/// gain the live-reload `<script>` automatically. Non-HTML content
/// types (`application/json`, RSS, etc.) skip injection — mirrors the
/// page-cache content-type sniffing in [`serve_page`].
/// `url_path` must be the path-and-query with the dev server's mount
/// prefix (issue #229) already stripped. Production Cloudflare routes
/// never see the dev prefix, so dev parity requires the same shape
/// here.
#[allow(clippy::too_many_arguments)]
async fn dispatch_ssr(
    set: &SsrRouteSet,
    url_path: &str,
    method: &Method,
    headers: &HeaderMap,
    body: &Bytes,
    lr_prefix: &str,
    add_trailing_slash: bool,
    mode: crate::ServerMode,
    publication_handle: Option<&crate::IslandsBundleUrl>,
    css_bundle_url: Option<&str>,
) -> Response {
    let mut req_headers: std::collections::BTreeMap<String, String> =
        std::collections::BTreeMap::new();
    for (name, value) in headers.iter() {
        if let Ok(v) = value.to_str() {
            let separator = if name == header::COOKIE { "; " } else { ", " };
            req_headers
                .entry(name.as_str().to_owned())
                .and_modify(|existing| {
                    existing.push_str(separator);
                    existing.push_str(v);
                })
                .or_insert_with(|| v.to_owned());
        }
    }
    let req = SsrRequest {
        method: method.as_str().to_string(),
        url_path: url_path.to_string(),
        headers: req_headers,
        body: body.to_vec(),
    };
    let resp = match set.dispatcher.dispatch(req).await {
        Ok(r) => r,
        Err(e) => {
            return ssr_error_response(url_path, &e.message, mode, publication_handle);
        }
    };
    // Managed HTML already carries its media type. A raw Response can
    // deliberately omit it, including on an empty redirect.
    let content_type = resp
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.as_str());
    let status = StatusCode::from_u16(resp.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut out = if let Some(content_type) = content_type {
        let is_html = content_type
            .split(';')
            .next()
            .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/html"));
        page_response_bytes(
            status,
            resp.body,
            content_type,
            is_html,
            lr_prefix,
            add_trailing_slash,
            mode,
            true,
            publication_handle,
            css_bundle_url,
        )
    } else {
        // IntoResponse for Vec<u8> would synthesize application/octet-stream.
        let mut out = (status, Body::from(resp.body)).into_response();
        if matches!(mode, crate::ServerMode::Dev) {
            out.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        }
        out
    };
    // Merge any extra headers the SSR handler set (Set-Cookie, Vary,
    // …). Skip headers `page_response_bytes` already wrote
    // (`content-type`, `cache-control`) so a handler that explicitly
    // sets `cache-control: public,max-age=60` doesn't silently lose to
    // our no-store default — instead the SSR header wins.
    //
    // `resp.headers` is an ordered `Vec<(name, value)>`, so a handler that
    // emits two `Set-Cookie` entries arrives here as two list items. We
    // track which names we've already seen so the FIRST occurrence of a
    // name `insert`s (overriding any default `page_response_bytes` wrote,
    // e.g. cache-control), and every subsequent occurrence of that same
    // name `append`s — preserving multiple `Set-Cookie` while still
    // letting a single override-style header replace the default.
    let mut seen: std::collections::HashSet<header::HeaderName> = std::collections::HashSet::new();
    for (k, v) in resp.headers.iter() {
        let lower = k.to_ascii_lowercase();
        // `page_response_bytes` rewrites the HTML body (livereload script,
        // doctype, head asset injection, base-prefix link rewrite), so any
        // Content-Length / Transfer-Encoding the handler returned is now
        // stale, and Connection is hop-by-hop. Drop them and let hyper
        // recompute framing from the rewritten body. (content-type is set
        // by `page_response_bytes`.)
        if matches!(
            lower.as_str(),
            "content-type"
                | "content-length"
                | "transfer-encoding"
                | "connection"
                | "x-zfb-dev-generation"
                | "x-zfb-dev-ready"
                | DEV_DOCUMENT_SOURCE_HEADER
        ) {
            continue;
        }
        if let Ok(name) = header::HeaderName::try_from(k.as_str()) {
            if let Ok(value) = HeaderValue::try_from(v) {
                if seen.insert(name.clone()) {
                    out.headers_mut().insert(name, value);
                } else {
                    out.headers_mut().append(name, value);
                }
            }
        }
    }
    out
}

/// Dispatch one request through a Rust-side embed handler registered
/// via [`crate::ServerBuilder::with_ssr_handler`] (issue #372).
///
/// The handler receives an [`axum::http::Request<Body>`] reconstructed
/// from the captured method, URL, headers, and body, plus the
/// pattern's captured params. The handler's response goes through
/// `IntoResponse` (already applied at registration time by
/// [`crate::embed_handlers::erase_handler`]), so handlers can return
/// strings, tuples, or full responses without further conversion at
/// the dispatch site.
///
/// The URL the handler sees has the dev-server mount prefix stripped —
/// matching the URL shape a production deployment would observe —
/// because handlers are expected to encode their patterns in the
/// no-prefix shape.
#[allow(clippy::too_many_arguments)]
async fn dispatch_embed_handler(
    handler: crate::embed_handlers::EmbedHandlerFn,
    params: crate::embed_handlers::RouteParams,
    uri: &Uri,
    method: &Method,
    headers: &HeaderMap,
    extensions: &Extensions,
    body: Bytes,
    base_prefix: Option<&str>,
    mode: crate::ServerMode,
    publication_handle: Option<&crate::IslandsBundleUrl>,
) -> Response {
    // Rebuild the inbound request so the handler sees a plain
    // `http::Request<Body>` — no axum-specific extractors required.
    // The URL is path-and-query with the dev server's mount prefix
    // stripped (mirrors the SSR dispatch shape).
    //
    // Per-request `Extensions` injected by
    // [`crate::middleware::apply_request_extension_layer`] are
    // forwarded verbatim so the handler can read host-supplied values
    // via `req.extensions().get::<T>()`.
    let stripped =
        strip_prefix_from_full_uri(uri, base_prefix).unwrap_or_else(|| uri.path().to_string());

    let mut builder = Request::builder().method(method.clone()).uri(&stripped);
    for (name, value) in headers.iter() {
        builder = builder.header(name, value);
    }
    let mut req = match builder.body(Body::from(body)) {
        Ok(r) => r,
        Err(e) => {
            return embed_handler_error_response(
                &format!("failed to rebuild request for embed handler: {e}"),
                mode,
                publication_handle,
            );
        }
    };
    *req.extensions_mut() = extensions.clone();

    let mut response = handler(req, params).await;
    // Strip framework-owned diagnostics even outside Dev. The outer Dev-only
    // HTML layer publishes the authoritative readiness snapshot.
    response.headers_mut().remove("x-zfb-dev-generation");
    response.headers_mut().remove("x-zfb-dev-ready");
    response.headers_mut().remove(DEV_DOCUMENT_SOURCE_HEADER);
    response
}

/// Build the HTML 5xx response served when reconstructing the request
/// for an embed handler fails. Should be unreachable in practice — the
/// inbound request was already a valid axum request — but the explicit
/// fallback avoids a panic if some future header/value combination
/// trips the `http::Request::builder` checks.
fn embed_handler_error_response(
    message: &str,
    mode: crate::ServerMode,
    publication_handle: Option<&crate::IslandsBundleUrl>,
) -> Response {
    // Dev mode: verbose body with the error detail. Preview/Embed: generic body
    // only; full detail is logged server-side so clients never see internal info.
    let body = if matches!(mode, crate::ServerMode::Dev) {
        format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>zfb dev \u{2014} handler error</title></head><body><h1>Handler dispatch error</h1><pre>{}</pre></body></html>",
            escape_html(message),
        )
    } else {
        tracing::error!(message, "embed handler dispatch error");
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Internal Server Error</title></head><body><h1>Internal Server Error</h1></body></html>".to_string()
    };
    let mut resp = (
        StatusCode::INTERNAL_SERVER_ERROR,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        )],
        body,
    )
        .into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    apply_dev_publication_headers_if_html(&mut resp, mode, publication_handle);
    resp
}

/// Build the HTML 5xx response served when [`SsrDispatcher::dispatch`]
/// returns an error. Surfaces the underlying message so the developer
/// sees the V8 stack trace instead of an empty 500.
fn ssr_error_response(
    url_path: &str,
    message: &str,
    mode: crate::ServerMode,
    publication_handle: Option<&crate::IslandsBundleUrl>,
) -> Response {
    // Dev mode: verbose body with path + V8 detail. Preview/Embed: generic body
    // only; full detail is logged server-side so clients never see internal info.
    let body = if matches!(mode, crate::ServerMode::Dev) {
        format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>zfb dev \u{2014} ssr error</title></head><body><h1>SSR error at <code>{}</code></h1><pre>{}</pre></body></html>",
            escape_html(url_path),
            escape_html(message),
        )
    } else {
        tracing::error!(url_path, message, "SSR dispatch error");
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Internal Server Error</title></head><body><h1>Internal Server Error</h1></body></html>".to_string()
    };
    let mut resp = (
        StatusCode::INTERNAL_SERVER_ERROR,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        )],
        body,
    )
        .into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    apply_dev_publication_headers_if_html(&mut resp, mode, publication_handle);
    resp
}

/// Origin gate for non-GET/HEAD requests reaching the dynamic dispatch
/// surfaces — plugin dev-middleware, embed handlers, request-time SSR
/// (issue #931 / #919). Thin `AppState`-shaped wrapper over
/// [`crate::plugin_middleware::origin_gate`] (issue #1544), which owns the
/// actual logic so the preview server can call the same gate without
/// building an `AppState`.
fn origin_rejection(state: &AppState, method: &Method, headers: &HeaderMap) -> Option<Response> {
    origin_gate(&state.host_validation, method, headers)
}

/// Build the `405 Method Not Allowed` response returned when a non-GET
/// request reaches the page-cache fallback (i.e. no plugin claimed the
/// URL or a plugin returned `Passthrough`). Mirrors what axum used to
/// emit for `get(...)` routes before issue #230 broadened the page
/// mounts to every HTTP method.
fn method_not_allowed_get_head() -> Response {
    Response::builder()
        .status(StatusCode::METHOD_NOT_ALLOWED)
        .header(header::ALLOW, HeaderValue::from_static("GET, HEAD"))
        .header(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))
        .body(axum::body::Body::empty())
        .expect("static 405 response builds")
}

/// Generate the lookup-key candidates for a given URL path.
///
/// `path` is the path WITHOUT a leading slash (the wildcard capture).
/// Empty string means "the root".
///
/// We return up to three candidates in priority order; the first hit
/// wins. The variants cover:
///
/// - exact match (`/blog/foo` → `/blog/foo`)
/// - directory-style with `index.html` (`/blog/foo` → `/blog/foo/index.html`)
/// - directory-style with trailing slash (`/blog/foo` → `/blog/foo/`)
pub(crate) fn lookup_keys(path: &str) -> Vec<String> {
    if path.is_empty() {
        return vec!["/".to_string(), "/index.html".to_string()];
    }
    // Normalise any trailing slash(es) once so `foo`, `foo/`, and
    // `foo//` all collapse to the same candidates.
    let stripped = path.trim_end_matches('/');
    if stripped.is_empty() {
        // The whole path was slashes — treat as root.
        return vec!["/".to_string(), "/index.html".to_string()];
    }
    vec![
        format!("/{stripped}"),
        format!("/{stripped}/index.html"),
        format!("/{stripped}/"),
    ]
}

/// Build a page response from a raw-bytes body with a custom
/// `Content-Type`, injecting the live-reload tag only for HTML
/// responses (Sub 49: non-HTML pages like RSS feeds or sitemaps must
/// not be polluted with a script tag — they'd fail XML parsers).
///
/// When `inject_reload` is `true` the body bytes are interpreted as a
/// UTF-8 HTML document (a reasonable assumption for dev-mode HTML).
/// Non-UTF-8 bytes in an HTML body are served as-is without injection
/// rather than panicking — a graceful degradation for the unlikely
/// case of a malformed page reaching the dev cache.
///
/// `base_prefix` is the dev server's mount prefix (issue #229) — empty
/// for the no-base case, or `"/foo"` when `base: "/foo/"` is set —
/// folded into the `<script src>` URL so the browser fetches the
/// live-reload JS at the prefixed path the dev server actually serves
/// it at.
///
/// `add_trailing_slash` mirrors `zfb.config.ts`'s `trailingSlash` field
/// so the dev-mode rewrite shape matches the canonical build-mode
/// shape (sub #234 / zudolab/zudo-doc#1579).
#[allow(clippy::too_many_arguments)]
pub(crate) fn page_response_bytes(
    status: StatusCode,
    body: Vec<u8>,
    content_type: &str,
    inject_reload: bool,
    base_prefix: &str,
    add_trailing_slash: bool,
    mode: crate::ServerMode,
    inject_islands: bool,
    publication_handle: Option<&crate::IslandsBundleUrl>,
    css_bundle_url: Option<&str>,
) -> Response {
    shape_response_bytes(
        status,
        body,
        content_type,
        inject_reload,
        base_prefix,
        add_trailing_slash,
        mode,
        inject_islands,
        publication_handle,
        css_bundle_url,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn shape_response_bytes(
    status: StatusCode,
    body: Vec<u8>,
    content_type: &str,
    inject_reload: bool,
    base_prefix: &str,
    add_trailing_slash: bool,
    mode: crate::ServerMode,
    inject_islands: bool,
    publication_handle: Option<&crate::IslandsBundleUrl>,
    css_bundle_url: Option<&str>,
    verbatim_body: bool,
) -> Response {
    // Live-reload script injection and the default `Cache-Control: no-
    // store` shaping are Dev-only — Preview and Embed callers want
    // production-shaped HTML responses (no SSE script, no aggressive
    // cache busting that would defeat a host's own caching policy).
    let is_dev = matches!(mode, crate::ServerMode::Dev);
    let inject_reload = inject_reload && is_dev;
    // Snapshot at the final response-shaping boundary, after any plugin,
    // redirect, SSR, or render-on-request await that selected this body.
    // Islands injection and readiness headers both derive from this one
    // clone, keeping document metadata temporally adjacent and atomic.
    let publication_state = if is_dev {
        current_publication_state(publication_handle)
    } else {
        None
    };
    let body_has_islands =
        std::str::from_utf8(&body).is_ok_and(|html| html.contains("data-zfb-island"));
    // Issue #377: dev-mode initial-load injection of the islands
    // `<script type="module">` tag. Gated to Dev mode so Preview/Embed
    // callers never ship the unhashed `/assets/islands.js` URL — that
    // would defeat production hashing for embedders running this server
    // off a built `dist/`. Also gated to HTML responses (`inject_reload`
    // doubles as the is-HTML signal — both flips are set by the same
    // call-site logic). When the bundle URL is empty/whitespace it is
    // treated as absent (the bin crate seeds the handle with `None`
    // when no `"use client"` islands exist).
    let islands_script_url = if is_dev && inject_reload && inject_islands {
        publication_state
            .as_ref()
            .and_then(|state| {
                state
                    .islands_urls_for_response(body_has_islands)
                    .first()
                    .map(String::as_str)
            })
            .map(str::trim)
            .filter(|u| !u.is_empty())
    } else {
        None
    };
    // Issue #494 / #498: dev-mode injection of the CSS `<link>` tag.
    // Same gate as islands — Dev mode only, HTML responses only.
    let css_link_url = if is_dev && inject_reload {
        css_bundle_url.map(str::trim).filter(|u| !u.is_empty())
    } else {
        None
    };
    let body_out: Vec<u8> = if inject_reload {
        // HTML should always be valid UTF-8; fall back to raw bytes on
        // the rare occasion it isn't so we don't panic in dev mode.
        match std::str::from_utf8(&body) {
            Ok(html) => {
                // Issue #228 + #229: when the dev server is mounted under a
                // `base` prefix, user-authored root-absolute `<a href>` /
                // `<form action>` in the cached HTML must be rewritten so
                // navigation under the prefix doesn't 404. Production
                // builds run the same pass on disk; the dev server runs it
                // in-flight per response. Empty prefix is a no-op (the
                // shared `compute_prefixed` short-circuits via idempotency)
                // so this only changes behaviour when a base IS set.
                let rewritten = if base_prefix.is_empty() || verbatim_body {
                    Cow::Borrowed(html)
                } else {
                    match zfb_build::link_base_rewrite::rewrite_links_in_html(
                        html,
                        base_prefix,
                        add_trailing_slash,
                    ) {
                        Ok(s) => Cow::Owned(s),
                        // Graceful degradation in dev mode: lol_html should
                        // not fail on the renderer's well-formed HTML, but
                        // if something pathological reaches us, serve the
                        // original bytes rather than 500ing the page.
                        Err(_) => Cow::Borrowed(html),
                    }
                };
                // Splice the CSS `<link>` and islands `<script type="module">`
                // tags into `<head>` (so livereload's `</body>`-anchored tag
                // still trails the rest of the body markup). The shared helper
                // is idempotent and a passthrough for bodies that have no
                // `</head>`. CSS is injected before islands so the stylesheet
                // loads first on initial page render.
                let with_head_assets = {
                    let assets = zfb_build::head_inject::ProdHeadAssets {
                        css_url: css_link_url.map(str::to_owned),
                        island_module_urls: islands_script_url
                            .map(|u| vec![u.to_string()])
                            .unwrap_or_default(),
                    };
                    if assets.is_empty() {
                        rewritten
                    } else {
                        Cow::Owned(
                            zfb_build::head_inject::inject_prod_head_assets(&rewritten, &assets)
                                .into_owned(),
                        )
                    }
                };
                inject_livereload_with_prefix(&with_head_assets, base_prefix).into_bytes()
            }
            Err(_) => body,
        }
    } else {
        body
    };

    // Issue #530: HTML5 doctype prepend for dev/preview SSR responses.
    // Mirrors the same guard in `crates/zfb-build/src/renderer.rs::render_one_inner`.
    // Gated on `text/html` (via the same split on `;` the renderer uses) so
    // non-HTML routes (XML, JSON, plain-text) are never touched. The helper
    // `needs_html5_doctype` further skips bodies that already declare a
    // doctype (case-insensitive, BOM-aware), preventing double-prepend.
    let is_html_content_type = content_type
        .split(';')
        .next()
        .map(|m| m.trim().eq_ignore_ascii_case("text/html"))
        .unwrap_or(false);
    let body_out: Vec<u8> = if is_html_content_type && !verbatim_body {
        match std::str::from_utf8(&body_out) {
            Ok(text) if zfb_build::head_inject::needs_html5_doctype(text) => {
                format!("{}{text}", zfb_build::head_inject::HTML5_DOCTYPE_PREFIX).into_bytes()
            }
            _ => body_out,
        }
    } else {
        body_out
    };

    // The Content-Type may come from a user frontmatter override and
    // therefore can't be statically validated; fall back to a safe
    // default if the value contains characters HTTP rejects.
    let ct_header = HeaderValue::try_from(content_type)
        .unwrap_or_else(|_| HeaderValue::from_static("text/html; charset=utf-8"));

    let mut resp = (status, [(header::CONTENT_TYPE, ct_header)], body_out).into_response();
    if is_dev {
        // `no-store` is a dev-server-only default — Preview / Embed
        // callers want browsers (and their own host caches) to respect
        // whatever cache policy the underlying handler set (or the
        // production CDN downstream will set).
        resp.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    // Issue #2556: publish readiness metadata only on Dev HTML responses.
    // Both values come from the same cloned publication state that supplied
    // the islands URL above, so the document cannot be split across
    // generations. A missing outer handle is treated as the initial pending
    // state so every Dev HTML response still carries an explicit signal;
    // production callers never receive these headers.
    if is_dev && is_html_content_type {
        apply_dev_publication_headers(&mut resp, publication_state.as_ref());
    }
    resp
}

#[cfg(test)]
mod tests {
    #[test]
    fn ssr_admission_path_strips_one_literal_trailing_slash_when_enabled() {
        use super::ssr_admission_path as key;
        assert_eq!(key("/live/first/", "/live/first/", true), "/live/first");
        assert_eq!(key("/request/", "/request/", true), "/request");
        assert_eq!(key("/docs/a/b/", "/docs/a/b/", true), "/docs/a/b");
        // Disabled, root, no slash, repeated slashes, extensions: unchanged.
        assert_eq!(key("/live/first/", "/live/first/", false), "/live/first/");
        assert_eq!(key("/", "/", true), "/");
        assert_eq!(key("/live/first", "/live/first", true), "/live/first");
        assert_eq!(key("/live/first//", "/live/first//", true), "/live/first//");
        assert_eq!(key("/feed.xml/", "/feed.xml/", true), "/feed.xml/");
        assert_eq!(key("/live/v1.2/", "/live/v1.2/", true), "/live/v1.2/");
        // An encoded `%2F` decodes to `/` but is not a literal trailing slash.
        assert_eq!(key("/live/a/", "/live/a%2F", true), "/live/a/");
        assert_eq!(key("/live/a//", "/live/a%2F/", true), "/live/a/");
        // An encoded dot is still an extension (the runtime decodes `%2E`).
        assert_eq!(key("/live/v1.2/", "/live/v1%2E2/", true), "/live/v1.2/");
    }

    use super::*;
    use crate::inject::LIVERELOAD_TAG;
    use crate::livereload::ReloadEvent;
    use crate::plugin_middleware::{
        PluginDispatchOutcome, PluginRegistration, PluginRequest, PluginResponseEncoding,
    };
    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use std::sync::{Arc, RwLock};
    use tokio::sync::broadcast;
    use tower::ServiceExt;

    fn test_state() -> AppState {
        let (tx, _rx) = broadcast::channel::<ReloadEvent>(16);
        let dist = std::env::temp_dir().join("zfb-test-dist");
        AppState {
            mode: crate::ServerMode::Dev,
            pages: PageCache::new(),
            broadcast: tx,
            dev_errors: Default::default(),
            plugins: None,
            injected_routes: None,
            ssr_routes: None,
            embed_handlers: None,
            dist_root: dist.clone(),
            // Tests don't exercise the dev/build split — alias to dist.
            html_root: dist,
            public_root: std::env::temp_dir().join("zfb-test-public"),
            base_prefix: None,
            trailing_slash: false,
            islands_bundle_url: None,
            css_bundle_url: None,
            host_validation: crate::host_validation::HostValidation::disabled(),
            render_on_request_hook: None,
            dev_route_diagnostics: None,
            redirects: None,
            // Tests use bogus/temp paths — canonical roots are not precomputed.
            canonical_html_root: None,
            canonical_dist_root: None,
            dev_assets_root: None,
            dev_dist_seed: true,
            canonical_public_root: None,
        }
    }

    fn test_state_with_base(prefix: &str) -> AppState {
        let (tx, _rx) = broadcast::channel::<ReloadEvent>(16);
        let dist = std::env::temp_dir().join("zfb-test-dist");
        AppState {
            mode: crate::ServerMode::Dev,
            pages: PageCache::new(),
            broadcast: tx,
            dev_errors: Default::default(),
            plugins: None,
            injected_routes: None,
            ssr_routes: None,
            embed_handlers: None,
            dist_root: dist.clone(),
            html_root: dist,
            public_root: std::env::temp_dir().join("zfb-test-public"),
            base_prefix: Some(prefix.to_string()),
            trailing_slash: false,
            islands_bundle_url: None,
            css_bundle_url: None,
            host_validation: crate::host_validation::HostValidation::disabled(),
            render_on_request_hook: None,
            dev_route_diagnostics: None,
            redirects: None,
            canonical_html_root: None,
            canonical_dist_root: None,
            dev_assets_root: None,
            dev_dist_seed: true,
            canonical_public_root: None,
        }
    }

    fn test_router(state: AppState) -> Router {
        // The dist/public roots on the state are bogus paths that
        // don't exist on disk, so the dist + public on-disk fallbacks
        // inside `serve_page` simply return None — which is fine: these
        // tests exercise the routing logic, not asset I/O. Tests that
        // need real on-disk fixtures override `dist_root` / `public_root`
        // on the AppState before calling `test_router`.
        build_router(state)
    }

    async fn body_string(resp: Response) -> String {
        let bytes = to_bytes(resp.into_body(), 1_000_000).await.unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    fn assert_dev_publication_headers(resp: &Response, generation: &str, ready: &str) {
        assert_eq!(
            resp.headers()
                .get("x-zfb-dev-generation")
                .and_then(|value| value.to_str().ok()),
            Some(generation),
        );
        assert_eq!(
            resp.headers()
                .get("x-zfb-dev-ready")
                .and_then(|value| value.to_str().ok()),
            Some(ready),
        );
    }

    fn embed_html_response_with_untrusted_dev_headers() -> Response {
        let mut response =
            axum::response::Html("<html><body>embedded</body></html>").into_response();
        response.headers_mut().insert(
            header::HeaderName::from_static("x-zfb-dev-generation"),
            HeaderValue::from_static("999"),
        );
        response.headers_mut().insert(
            header::HeaderName::from_static("x-zfb-dev-ready"),
            HeaderValue::from_static("false"),
        );
        response.headers_mut().insert(
            DEV_DOCUMENT_SOURCE_HEADER,
            HeaderValue::from_static("dist-seed"),
        );
        response
    }

    #[test]
    fn framework_html_errors_publish_dev_readiness_headers() {
        let pending = Arc::new(RwLock::new(crate::DevPublicationState::pending()));
        let embed_error = embed_handler_error_response(
            "request reconstruction failed",
            crate::ServerMode::Dev,
            Some(&pending),
        );
        assert_dev_publication_headers(&embed_error, "0", "false");

        let mut ready = crate::DevPublicationState::from_islands_url(None);
        ready.begin_document_update();
        assert!(ready.commit_document_update(crate::DocumentSlot::Published));
        let ready = Arc::new(RwLock::new(ready));
        let ssr_error = ssr_error_response(
            "/broken",
            "renderer failed",
            crate::ServerMode::Dev,
            Some(&ready),
        );
        assert_dev_publication_headers(&ssr_error, "1", "true");
    }

    #[test]
    fn framework_html_errors_omit_dev_readiness_headers_in_preview() {
        let publication = Arc::new(RwLock::new(crate::DevPublicationState::pending()));
        let responses = [
            embed_handler_error_response(
                "request reconstruction failed",
                crate::ServerMode::Preview,
                Some(&publication),
            ),
            ssr_error_response(
                "/broken",
                "renderer failed",
                crate::ServerMode::Preview,
                Some(&publication),
            ),
        ];

        for response in responses {
            assert!(response.headers().get("x-zfb-dev-generation").is_none());
            assert!(response.headers().get("x-zfb-dev-ready").is_none());
            assert_eq!(
                response.headers().get(header::CACHE_CONTROL),
                Some(&HeaderValue::from_static("no-store")),
            );
        }
    }

    #[tokio::test]
    async fn embed_handler_html_cannot_override_dev_readiness_headers() {
        let mut state = test_state();
        state.islands_bundle_url = Some(Arc::new(RwLock::new(
            crate::DevPublicationState::from_islands_url(None),
        )));
        state.embed_handlers = Some(crate::embed_handlers::EmbedHandlerSet::new(vec![
            crate::embed_handlers::EmbedHandler {
                pattern: "/embedded".to_string(),
                handler: crate::embed_handlers::erase_handler_for_test(|_req, _params| async {
                    embed_html_response_with_untrusted_dev_headers()
                }),
            },
        ]));

        let response = test_router(state)
            .oneshot(
                Request::builder()
                    .uri("/embedded")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert_dev_publication_headers(&response, "0", "true");
        assert!(!response.headers().contains_key(DEV_DOCUMENT_SOURCE_HEADER));
    }

    #[tokio::test]
    async fn successful_embed_handler_html_omits_dev_headers_in_preview() {
        let mut state = test_state();
        state.mode = crate::ServerMode::Preview;
        state.islands_bundle_url = Some(Arc::new(RwLock::new(
            crate::DevPublicationState::from_islands_url(None),
        )));
        state.embed_handlers = Some(crate::embed_handlers::EmbedHandlerSet::new(vec![
            crate::embed_handlers::EmbedHandler {
                pattern: "/embedded".to_string(),
                handler: crate::embed_handlers::erase_handler_for_test(|_req, _params| async {
                    embed_html_response_with_untrusted_dev_headers()
                }),
            },
        ]));

        let response = test_router(state)
            .oneshot(
                Request::builder()
                    .uri("/embedded")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().get("x-zfb-dev-generation").is_none());
        assert!(response.headers().get("x-zfb-dev-ready").is_none());
        assert!(!response.headers().contains_key(DEV_DOCUMENT_SOURCE_HEADER));
    }

    /// Issue #534 regression — on a cache miss the page handler must read
    /// HTML from `state.html_root`, NOT from `state.dist_root`. In `zfb
    /// dev` the two point at different directories: dev writes per-route
    /// HTML to `<project>/.zfb-build/dev-pages/`, the production output
    /// stays in `<project>/dist/`. Wiring this fallback to `dist_root`
    /// (the historical bug) would mean dev served the most recent
    /// `pnpm build` output instead of the dev pipeline's edits.
    ///
    /// Falsifiability: flipping the read in `serve_page` from
    /// `&state.html_root` back to `&state.dist_root` causes the
    /// `assert!(body.contains("dev-page"))` to fail — the request would
    /// either 404 (no file at the dist_root path) or serve the
    /// `prod-build` body from the other tempdir.
    #[tokio::test]
    async fn disk_fallback_reads_html_root_not_dist_root() {
        use tempfile::TempDir;
        let (tx, _rx) = broadcast::channel::<ReloadEvent>(16);

        // Two separate on-disk roots. `dist_root` mimics what an
        // earlier `pnpm build` left behind; `html_root` is dev's
        // own per-route output dir.
        let dist_dir = TempDir::new().expect("dist tempdir");
        let html_dir = TempDir::new().expect("html tempdir");

        // The disk fallback probes `<root>/<trimmed>/index.html`
        // first, so create the file under that shape on the dev side.
        let html_page_dir = html_dir.path().join("blog");
        std::fs::create_dir_all(&html_page_dir).expect("mk html subdir");
        std::fs::write(
            html_page_dir.join("index.html"),
            "<html><body>dev-page-from-html_root</body></html>",
        )
        .expect("write dev html");

        // Put a different page at the dist_root path so a wrong wiring
        // would serve THIS body and fail the assertion below.
        let dist_page_dir = dist_dir.path().join("blog");
        std::fs::create_dir_all(&dist_page_dir).expect("mk dist subdir");
        std::fs::write(
            dist_page_dir.join("index.html"),
            "<html><body>prod-build-leftover-from-dist_root</body></html>",
        )
        .expect("write dist html");

        let state = AppState {
            mode: crate::ServerMode::Dev,
            pages: PageCache::new(),
            broadcast: tx,
            dev_errors: Default::default(),
            plugins: None,
            injected_routes: None,
            ssr_routes: None,
            embed_handlers: None,
            dist_root: dist_dir.path().to_path_buf(),
            html_root: html_dir.path().to_path_buf(),
            public_root: std::env::temp_dir().join("zfb-test-public"),
            base_prefix: None,
            trailing_slash: false,
            islands_bundle_url: None,
            css_bundle_url: None,
            host_validation: crate::host_validation::HostValidation::disabled(),
            render_on_request_hook: None,
            dev_route_diagnostics: None,
            redirects: None,
            canonical_html_root: None,
            canonical_dist_root: None,
            dev_assets_root: None,
            dev_dist_seed: true,
            canonical_public_root: None,
        };
        // Cache miss — the fallback must read from html_root.
        let router = test_router(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/blog/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_string(resp).await;
        assert!(
            body.contains("dev-page-from-html_root"),
            "disk fallback must read from html_root; got body:\n{body}",
        );
        assert!(
            !body.contains("prod-build-leftover-from-dist_root"),
            "disk fallback must NOT read from dist_root; got body:\n{body}",
        );
    }

    /// Issues #1057 / #1182 / #1390 — the boot-lazy prebuilt-seed leg. In
    /// Dev, when the in-memory cache, `html_root`, AND `public_root` all
    /// miss (a cold dev server before the deferred renderer publishes /
    /// re-renders the route), `serve_page` must serve the prebuilt
    /// `dist_root` copy as the before-first-render seed. This is the last
    /// leg that makes the documented
    /// `PageCache → html_root → public_root → dist_root → 404` waterfall
    /// real — without it every SSG route 404s during the boot-lazy window.
    ///
    /// Falsifiability: deleting the Dev-gated `read_from_dist(dist_root, …)`
    /// leg in `serve_page` makes this request fall through to the dev 404
    /// and the `assert_eq!(status, OK)` / body assertion fail.
    #[tokio::test]
    async fn dev_serves_prebuilt_dist_seed_when_html_root_misses() {
        use tempfile::TempDir;
        let (tx, _rx) = broadcast::channel::<ReloadEvent>(16);

        // `html_root` is dev's (empty) scratch dir; `dist_root` holds the
        // prior `zfb build` output — the boot-lazy seed.
        let dist_dir = TempDir::new().expect("dist tempdir");
        let html_dir = TempDir::new().expect("html tempdir");

        let dist_page_dir = dist_dir.path().join("blog");
        std::fs::create_dir_all(&dist_page_dir).expect("mk dist subdir");
        std::fs::write(
            dist_page_dir.join("index.html"),
            "<html><body>prebuilt-dist-seed</body></html>",
        )
        .expect("write dist seed html");
        std::fs::write(dist_dir.path().join("feed.xml"), "<feed/>").unwrap();
        let publication = Arc::new(RwLock::new(crate::DevPublicationState::pending()));

        let state = AppState {
            mode: crate::ServerMode::Dev,
            pages: PageCache::new(),
            broadcast: tx,
            dev_errors: Default::default(),
            plugins: None,
            injected_routes: None,
            ssr_routes: None,
            embed_handlers: None,
            dist_root: dist_dir.path().to_path_buf(),
            html_root: html_dir.path().to_path_buf(),
            public_root: std::env::temp_dir().join("zfb-test-public"),
            base_prefix: None,
            trailing_slash: false,
            islands_bundle_url: Some(Arc::clone(&publication)),
            css_bundle_url: None,
            host_validation: crate::host_validation::HostValidation::disabled(),
            render_on_request_hook: None,
            dev_route_diagnostics: None,
            redirects: None,
            canonical_html_root: None,
            canonical_dist_root: None,
            dev_assets_root: None,
            dev_dist_seed: true,
            canonical_public_root: None,
        };
        let router = test_router(state);

        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/blog/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers()["x-zfb-dev-document-source"], "dist-seed");
        assert_eq!(resp.headers()["x-zfb-dev-ready"], "false");
        let get_headers = resp.headers().clone();
        let body = body_string(resp).await;
        assert!(
            body.contains("prebuilt-dist-seed"),
            "Dev boot-lazy seed leg must serve the prebuilt dist_root copy when \
             html_root misses; got body:\n{body}",
        );
        assert!(body.contains("<body><p data-zfb-dev-dist-seed"));
        assert!(body.contains("/__zfb/livereload.js"));

        let head = send(
            &router,
            Request::builder()
                .method(Method::HEAD)
                .uri("/blog/")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(head.status(), StatusCode::OK);
        for name in ["x-zfb-dev-document-source", "content-type", "cache-control"] {
            assert_eq!(head.headers()[name], get_headers[name]);
        }
        assert!(body_string(head).await.is_empty());

        let feed = send(
            &router,
            Request::builder()
                .uri("/feed.xml")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(feed.status(), StatusCode::OK);
        assert!(!feed.headers().contains_key("x-zfb-dev-document-source"));
        assert_eq!(body_string(feed).await, "<feed/>");

        *publication.write().unwrap() = crate::DevPublicationState::from_islands_url(None);
        let still_seed = send(
            &router,
            Request::builder()
                .uri("/blog/")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(still_seed.status(), StatusCode::OK);
        assert_eq!(still_seed.headers()["x-zfb-dev-ready"], "true");
        assert_eq!(
            still_seed.headers()["x-zfb-dev-document-source"],
            "dist-seed"
        );
        assert!(body_string(still_seed).await.contains("previous build"));

        assert_eq!(
            std::fs::read_to_string(dist_page_dir.join("index.html")).unwrap(),
            "<html><body>prebuilt-dist-seed</body></html>"
        );
        let current_dir = html_dir.path().join("blog");
        std::fs::create_dir(&current_dir).unwrap();
        std::fs::write(current_dir.join("index.html"), "<body>current page</body>").unwrap();
        let fresh = send(
            &router,
            Request::builder()
                .uri("/blog/")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(fresh.status(), StatusCode::OK);
        assert!(!fresh.headers().contains_key("x-zfb-dev-document-source"));
        let body = body_string(fresh).await;
        assert!(body.contains("current page"));
        assert!(!body.contains("data-zfb-dev-dist-seed"));
    }

    /// Companion to `dev_serves_prebuilt_dist_seed_when_html_root_misses`:
    /// the seed leg is Dev-GATED. In Preview / Embed the two roots are
    /// equal in production, but here we deliberately point them at
    /// DIFFERENT dirs (only `dist_root` has the file) and assert a
    /// non-Dev server does NOT reach into `dist_root` behind the
    /// `html_root` miss — it 404s. This pins the `matches!(mode, Dev)`
    /// gate: flipping it to unconditional would serve the file and fail
    /// the `NOT_FOUND` assertion.
    #[tokio::test]
    async fn preview_does_not_serve_dist_seed_behind_html_root_miss() {
        use tempfile::TempDir;
        let (tx, _rx) = broadcast::channel::<ReloadEvent>(16);

        let dist_dir = TempDir::new().expect("dist tempdir");
        let html_dir = TempDir::new().expect("html tempdir");

        let dist_page_dir = dist_dir.path().join("blog");
        std::fs::create_dir_all(&dist_page_dir).expect("mk dist subdir");
        std::fs::write(
            dist_page_dir.join("index.html"),
            "<html><body>prebuilt-dist-seed</body></html>",
        )
        .expect("write dist seed html");

        let state = AppState {
            mode: crate::ServerMode::Preview,
            pages: PageCache::new(),
            broadcast: tx,
            dev_errors: Default::default(),
            plugins: None,
            injected_routes: None,
            ssr_routes: None,
            embed_handlers: None,
            dist_root: dist_dir.path().to_path_buf(),
            html_root: html_dir.path().to_path_buf(),
            public_root: std::env::temp_dir().join("zfb-test-public"),
            base_prefix: None,
            trailing_slash: false,
            islands_bundle_url: None,
            css_bundle_url: None,
            host_validation: crate::host_validation::HostValidation::disabled(),
            render_on_request_hook: None,
            dev_route_diagnostics: None,
            redirects: None,
            canonical_html_root: None,
            canonical_dist_root: None,
            dev_assets_root: None,
            dev_dist_seed: true,
            canonical_public_root: None,
        };
        let router = test_router(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/blog/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::NOT_FOUND,
            "the Dev-gated dist_root seed leg must NOT fire in Preview/Embed mode",
        );
    }

    /// Boundary round-trip (issues #1768, #5154) through the REAL serve
    /// waterfall: a slug carrying a space and a non-ASCII char (and, on Unix,
    /// `?`) is stored on disk under its decoded name, exactly as the renderer
    /// writes it. A request for the percent-encoded URL must dispatch through
    /// the waterfall and serve those bytes. Windows cannot create a filename
    /// containing `?` (os error 123), so that host keeps the space and
    /// non-ASCII characters that still require percent-encoding.
    #[tokio::test]
    async fn serve_waterfall_round_trips_special_char_slug() {
        use tempfile::TempDir;

        let html_dir = TempDir::new().expect("html tempdir");
        // Decoded output path for a slug with a space and a non-ASCII char.
        // Unix also stores `?` in the decoded name (`a?b c\u{e9}`); Windows
        // cannot create that filename (os error 123), so the Windows fixture
        // keeps the space and non-ASCII characters that still require
        // percent-encoding on the request URL.
        #[cfg(windows)]
        let (slug_dir, request_uri) = ("ab c\u{e9}", "/blog/ab%20c%C3%A9");
        #[cfg(not(windows))]
        let (slug_dir, request_uri) = ("a?b c\u{e9}", "/blog/a%3Fb%20c%C3%A9");
        let page_dir = html_dir.path().join("blog").join(slug_dir);
        std::fs::create_dir_all(&page_dir).expect("mk canonical page dir");
        std::fs::write(
            page_dir.join("index.html"),
            "<html><body>special-char-slug-page</body></html>",
        )
        .expect("write canonical html");

        let mut state = test_state();
        state.html_root = html_dir.path().to_path_buf();
        state.dist_root = html_dir.path().to_path_buf();
        let router = test_router(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .uri(request_uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_string(resp).await;
        assert!(
            body.contains("special-char-slug-page"),
            "encoded request must resolve the canonical on-disk page; got:\n{body}",
        );
    }

    /// EXACTLY ONE decode through the waterfall (issues #1768, #5154): a
    /// `%252F` request decodes a single level to the literal `%2F` and
    /// resolves the on-disk `blog/a%2Fb/index.html`. A `%2F` (single-encoded slash) request is
    /// decoded by axum into a real `/`, becomes the two-segment `blog/a/b`,
    /// and must NOT resolve the single-segment page — proving no second decode
    /// collapses the encoded slash.
    #[tokio::test]
    async fn serve_waterfall_double_encoded_slash_decodes_exactly_once() {
        use tempfile::TempDir;

        let html_dir = TempDir::new().expect("html tempdir");
        let page_dir = html_dir.path().join("blog").join("a%2Fb");
        std::fs::create_dir_all(&page_dir).expect("mk canonical page dir");
        std::fs::write(
            page_dir.join("index.html"),
            "<html><body>double-encoded-slash-page</body></html>",
        )
        .expect("write canonical html");

        let mut state = test_state();
        state.html_root = html_dir.path().to_path_buf();
        state.dist_root = html_dir.path().to_path_buf();
        let router = test_router(state);

        let ok = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/blog/a%252Fb")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK);
        let ok_body = body_string(ok).await;
        assert!(
            ok_body.contains("double-encoded-slash-page"),
            "`%252F` must decode exactly once and resolve the `%2F` page; got:\n{ok_body}",
        );

        // `%2F` decodes to a real `/` at the axum layer → two segments → miss.
        let miss = router
            .oneshot(
                Request::builder()
                    .uri("/blog/a%2Fb")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            miss.status(),
            StatusCode::NOT_FOUND,
            "a single-encoded `%2F` must not resolve the single-segment page",
        );
    }

    /// Issue #1390 (review regression guard) — a live `public/` file must
    /// win over a same-named STALE copy in the prebuilt `dist_root` seed.
    /// `zfb build`'s `copy_public_dir` mirrors `public/*` into `dist/`, so
    /// after a build both roots hold e.g. `logo.svg`; dev serves `public/`
    /// live but `dist_root` is frozen for the session. The seed leg is
    /// therefore ordered AFTER `public_root` so an edit to `public/logo.svg`
    /// is served, not the stale build copy.
    ///
    /// Falsifiability: moving the Dev `dist_root` leg back BEFORE the
    /// `public_root` leg makes this serve `stale-dist-copy` and fail.
    #[tokio::test]
    async fn dev_live_public_wins_over_stale_dist_seed() {
        use tempfile::TempDir;
        let (tx, _rx) = broadcast::channel::<ReloadEvent>(16);

        let dist_dir = TempDir::new().expect("dist tempdir");
        let html_dir = TempDir::new().expect("html tempdir");
        let public_dir = TempDir::new().expect("public tempdir");

        // Same URL present in BOTH the frozen dist seed and
        // the live public dir, with different bodies.
        for name in ["logo.svg", "status.html"] {
            std::fs::write(dist_dir.path().join(name), "stale-dist-copy").expect("write dist copy");
            std::fs::write(public_dir.path().join(name), "live-public-edit")
                .expect("write public file");
        }

        let state = AppState {
            mode: crate::ServerMode::Dev,
            pages: PageCache::new(),
            broadcast: tx,
            dev_errors: Default::default(),
            plugins: None,
            injected_routes: None,
            ssr_routes: None,
            embed_handlers: None,
            dist_root: dist_dir.path().to_path_buf(),
            html_root: html_dir.path().to_path_buf(),
            public_root: public_dir.path().to_path_buf(),
            base_prefix: None,
            trailing_slash: false,
            islands_bundle_url: None,
            css_bundle_url: None,
            host_validation: crate::host_validation::HostValidation::disabled(),
            render_on_request_hook: None,
            dev_route_diagnostics: None,
            redirects: None,
            canonical_html_root: None,
            canonical_dist_root: None,
            dev_assets_root: None,
            dev_dist_seed: true,
            canonical_public_root: None,
        };
        let router = test_router(state);

        for path in ["/logo.svg", "/status.html"] {
            let resp = send(
                &router,
                Request::builder().uri(path).body(Body::empty()).unwrap(),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::OK);
            assert!(!resp.headers().contains_key("x-zfb-dev-document-source"));
            let body = body_string(resp).await;
            assert!(!body.contains("data-zfb-dev-dist-seed"));
            assert!(
                body.contains("live-public-edit") && !body.contains("stale-dist-copy"),
                "live public/ file must win over the stale dist_root seed copy (#1390); \
                 got body:\n{body}",
            );
        }
    }

    #[tokio::test]
    async fn static_html_asset_publishes_dev_readiness_headers() {
        use tempfile::TempDir;

        let dist = TempDir::new().expect("dist tempdir");
        let assets = dist.path().join("assets");
        std::fs::create_dir_all(&assets).unwrap();
        std::fs::write(
            assets.join("status.html"),
            "<!doctype html><html><body>status</body></html>",
        )
        .unwrap();

        let mut state = test_state();
        state.dist_root = dist.path().to_path_buf();
        state.islands_bundle_url = Some(Arc::new(RwLock::new(
            crate::DevPublicationState::from_islands_url(None),
        )));

        let response = build_router(state)
            .oneshot(
                Request::builder()
                    .uri("/assets/status.html")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert_dev_publication_headers(&response, "0", "true");
    }

    /// Issue #1189 wiring: `build_core_router` must mount `/assets/*` as a
    /// TWO-ROOT lookup when `dev_assets_root` is `Some` — the isolated
    /// dev-assets dir first, with `dist/assets/` as the boot-lazy-seed
    /// fallback. This exercises the `layered`-vs-`new` branch end-to-end
    /// through the real router (not `ContainedAssetsService` in isolation),
    /// and proves the writer-dir == mount-primary-dir invariant: dev's
    /// stable stylesheet survives a concurrent `zfb build` wiping `dist/`.
    #[tokio::test]
    async fn assets_mount_serves_dev_assets_first_with_dist_fallback() {
        use tempfile::TempDir;
        let (tx, _rx) = broadcast::channel::<ReloadEvent>(16);

        let dev_assets_dir = TempDir::new().expect("dev-assets tempdir");
        let dist_dir = TempDir::new().expect("dist tempdir");

        // Dev writes its STABLE stylesheet into the isolated dev-assets root.
        let dev_assets = dev_assets_dir.path().join("assets");
        std::fs::create_dir_all(&dev_assets).unwrap();
        std::fs::write(dev_assets.join("styles.css"), b"body{color:blue}").unwrap();

        // A prior `zfb build` left a HASHED seed asset in `dist/assets/`.
        let dist_assets = dist_dir.path().join("assets");
        std::fs::create_dir_all(&dist_assets).unwrap();
        std::fs::write(dist_assets.join("styles-abc123.css"), b"seed{}").unwrap();

        let state = AppState {
            mode: crate::ServerMode::Dev,
            pages: PageCache::new(),
            broadcast: tx,
            dev_errors: Default::default(),
            plugins: None,
            injected_routes: None,
            ssr_routes: None,
            embed_handlers: None,
            dist_root: dist_dir.path().to_path_buf(),
            html_root: std::env::temp_dir().join("zfb-test-html-1189"),
            public_root: std::env::temp_dir().join("zfb-test-public-1189"),
            base_prefix: None,
            trailing_slash: false,
            islands_bundle_url: None,
            css_bundle_url: None,
            host_validation: crate::host_validation::HostValidation::disabled(),
            render_on_request_hook: None,
            dev_route_diagnostics: None,
            redirects: None,
            canonical_html_root: None,
            canonical_dist_root: None,
            dev_assets_root: Some(dev_assets_dir.path().to_path_buf()),
            dev_dist_seed: true,
            canonical_public_root: None,
        };
        let router = build_router(state);

        // Stable stylesheet comes from the isolated dev-assets root (primary).
        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/assets/styles.css")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "dev stylesheet must serve from the dev-assets primary root"
        );
        assert_eq!(body_string(resp).await, "body{color:blue}");

        // The hashed seed asset falls through to the `dist/assets/` fallback.
        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/assets/styles-abc123.css")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "boot-lazy seed asset must serve from the dist fallback root"
        );

        // Simulate a concurrent `zfb build` wiping `dist/`. The isolated dev
        // stylesheet is untouched; before #1189 it lived in `dist/assets/`
        // and this would 404.
        drop(dist_dir);

        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/assets/styles.css")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "isolated dev stylesheet must survive a dist/ wipe (#1189)"
        );
        assert_eq!(body_string(resp).await, "body{color:blue}");
    }

    /// Issue #3344 — an `AppState` with the dist-seed roots under test and
    /// every other field inert.
    fn dist_seed_state(
        mode: crate::ServerMode,
        dist_root: &std::path::Path,
        html_root: &std::path::Path,
        dev_assets_root: Option<&std::path::Path>,
        dev_dist_seed: bool,
    ) -> AppState {
        let (tx, _rx) = broadcast::channel::<ReloadEvent>(16);
        AppState {
            mode,
            pages: PageCache::new(),
            broadcast: tx,
            dev_errors: Default::default(),
            plugins: None,
            injected_routes: None,
            ssr_routes: None,
            embed_handlers: None,
            dist_root: dist_root.to_path_buf(),
            html_root: html_root.to_path_buf(),
            public_root: std::env::temp_dir().join("zfb-test-public-3344"),
            base_prefix: None,
            trailing_slash: false,
            islands_bundle_url: None,
            css_bundle_url: None,
            host_validation: crate::host_validation::HostValidation::disabled(),
            render_on_request_hook: None,
            dev_route_diagnostics: None,
            redirects: None,
            canonical_html_root: None,
            canonical_dist_root: None,
            dev_assets_root: dev_assets_root.map(std::path::Path::to_path_buf),
            dev_dist_seed,
            canonical_public_root: None,
        }
    }

    /// Issue #3344 — a prebuilt `dist/` the way a past `zfb build` leaves it:
    /// one HTML route and one hashed stylesheet, both carrying that build's
    /// define.
    fn write_prebuilt_dist(dist: &std::path::Path) {
        std::fs::create_dir_all(dist.join("blog")).unwrap();
        std::fs::write(
            dist.join("blog/index.html"),
            "<html><body>prebuilt-dist-seed</body></html>",
        )
        .unwrap();
        std::fs::create_dir_all(dist.join("assets")).unwrap();
        std::fs::write(dist.join("assets/styles-abc123.css"), b"seed{}").unwrap();
    }

    async fn get(router: &Router, uri: &str) -> (StatusCode, String) {
        let resp = router
            .clone()
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        (status, body_string(resp).await)
    }

    /// Issue #3344 — under a scratch dir (`dev_dist_seed: false`) a prebuilt
    /// `dist/<route>/index.html` is NOT served behind an `html_root` miss: the
    /// request gets the controlled dev 404. This is also the stale-document
    /// fallback, so a stale route cannot resurrect another build's define.
    #[tokio::test]
    async fn dev_without_dist_seed_does_not_serve_prebuilt_dist_html() {
        use tempfile::TempDir;
        let dist_dir = TempDir::new().unwrap();
        let html_dir = TempDir::new().unwrap();
        write_prebuilt_dist(dist_dir.path());

        let router = build_router(dist_seed_state(
            crate::ServerMode::Dev,
            dist_dir.path(),
            html_dir.path(),
            None,
            false,
        ));
        let (status, body) = get(&router, "/blog/").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert!(body.contains("404 — page not in cache"), "{body}");
        assert!(!body.contains("prebuilt-dist-seed"), "{body}");
        assert!(!body.contains("data-zfb-dev-dist-seed"), "{body}");

        // Same tree, seed enabled: today's behavior.
        let router = build_router(dist_seed_state(
            crate::ServerMode::Dev,
            dist_dir.path(),
            html_dir.path(),
            None,
            true,
        ));
        let (status, body) = get(&router, "/blog/").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.contains("prebuilt-dist-seed"), "{body}");
    }

    /// Issue #3344 — under a scratch dir `/assets/*` mounts the dev-assets
    /// root alone: a hashed `dist/assets/` file 404s while the dev-written
    /// stylesheet is still served. With the seed enabled both are served.
    #[tokio::test]
    async fn dev_without_dist_seed_does_not_serve_dist_assets() {
        use tempfile::TempDir;
        let dist_dir = TempDir::new().unwrap();
        let html_dir = TempDir::new().unwrap();
        let dev_assets_dir = TempDir::new().unwrap();
        write_prebuilt_dist(dist_dir.path());
        std::fs::create_dir_all(dev_assets_dir.path().join("assets")).unwrap();
        std::fs::write(
            dev_assets_dir.path().join("assets/styles.css"),
            b"body{color:blue}",
        )
        .unwrap();

        let router = build_router(dist_seed_state(
            crate::ServerMode::Dev,
            dist_dir.path(),
            html_dir.path(),
            Some(dev_assets_dir.path()),
            false,
        ));
        assert_eq!(
            get(&router, "/assets/styles.css").await,
            (StatusCode::OK, "body{color:blue}".to_string())
        );
        assert_eq!(
            get(&router, "/assets/styles-abc123.css").await.0,
            StatusCode::NOT_FOUND
        );

        let router = build_router(dist_seed_state(
            crate::ServerMode::Dev,
            dist_dir.path(),
            html_dir.path(),
            Some(dev_assets_dir.path()),
            true,
        ));
        assert_eq!(
            get(&router, "/assets/styles.css").await,
            (StatusCode::OK, "body{color:blue}".to_string())
        );
        assert_eq!(
            get(&router, "/assets/styles-abc123.css").await,
            (StatusCode::OK, "seed{}".to_string())
        );
    }

    // -----------------------------------------------------------------------
    // Issue #4233 — `zfb dev` serves the live `public/assets/` through the
    // contained `/assets` mount: dev-assets → public/assets → dist seed.
    // -----------------------------------------------------------------------

    /// The `zfb dev` tree for #4233: `dist/`, `html_root`, the isolated
    /// dev-assets root, and a project `public/` — all real tempdirs, none
    /// populated.
    struct PublicAssetsTree {
        dist: tempfile::TempDir,
        html: tempfile::TempDir,
        dev_assets: tempfile::TempDir,
        public: tempfile::TempDir,
    }

    impl PublicAssetsTree {
        fn new() -> Self {
            Self {
                dist: tempfile::TempDir::new().unwrap(),
                html: tempfile::TempDir::new().unwrap(),
                dev_assets: tempfile::TempDir::new().unwrap(),
                public: tempfile::TempDir::new().unwrap(),
            }
        }

        fn public_assets(&self) -> std::path::PathBuf {
            self.public.path().join("assets")
        }

        fn write(dir: &std::path::Path, rel: &str, bytes: &[u8]) {
            let path = dir.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }

        fn write_public(&self, rel: &str, bytes: &[u8]) {
            Self::write(&self.public_assets(), rel, bytes);
        }

        fn write_dev(&self, rel: &str, bytes: &[u8]) {
            Self::write(&self.dev_assets.path().join("assets"), rel, bytes);
        }

        fn write_dist(&self, rel: &str, bytes: &[u8]) {
            Self::write(&self.dist.path().join("assets"), rel, bytes);
        }

        /// A Dev `AppState` over this tree: `dist_seed_state` with the
        /// `public_root` override.
        fn state(&self, dev_dist_seed: bool) -> AppState {
            let mut state = dist_seed_state(
                crate::ServerMode::Dev,
                self.dist.path(),
                self.html.path(),
                Some(self.dev_assets.path()),
                dev_dist_seed,
            );
            state.public_root = self.public.path().to_path_buf();
            state
        }

        fn router(&self, dev_dist_seed: bool) -> Router {
            build_router(self.state(dev_dist_seed))
        }
    }

    async fn send(router: &Router, req: Request<Body>) -> Response {
        router.clone().oneshot(req).await.unwrap()
    }

    fn header_str(resp: &Response, name: header::HeaderName) -> String {
        resp.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string()
    }

    /// The issue's repro: no `dist/` at all, `public/assets/example.png`
    /// must answer `/assets/example.png` with its bytes and MIME, with and
    /// without the dist seed (scratch dir), and SVG keeps its own type.
    #[tokio::test]
    async fn dev_serves_public_assets_without_dist() {
        let tree = PublicAssetsTree::new();
        std::fs::remove_dir(tree.dist.path()).unwrap();
        let png: &[u8] = b"\x89PNG\r\n\x1a\nexample";
        tree.write_public("example.png", png);
        tree.write_public(
            "icons/logo.svg",
            b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
        );

        for dev_dist_seed in [true, false] {
            let router = tree.router(dev_dist_seed);
            let resp = send(
                &router,
                Request::builder()
                    .uri("/assets/example.png")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::OK, "seed={dev_dist_seed}");
            assert_eq!(header_str(&resp, header::CONTENT_TYPE), "image/png");
            let body = to_bytes(resp.into_body(), 1_000_000).await.unwrap();
            assert_eq!(&body[..], png, "seed={dev_dist_seed}");

            let resp = send(
                &router,
                Request::builder()
                    .uri("/assets/icons/logo.svg")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::OK, "seed={dev_dist_seed}");
            assert_eq!(header_str(&resp, header::CONTENT_TYPE), "image/svg+xml");
        }
    }

    #[tokio::test]
    async fn dev_public_assets_head_returns_headers_without_body() {
        let tree = PublicAssetsTree::new();
        tree.write_public("example.png", b"0123456789");
        let router = tree.router(false);
        let resp = send(
            &router,
            Request::builder()
                .method(Method::HEAD)
                .uri("/assets/example.png")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(header_str(&resp, header::CONTENT_TYPE), "image/png");
        assert_eq!(header_str(&resp, header::CONTENT_LENGTH), "10");
        let body = to_bytes(resp.into_body(), 1_000_000).await.unwrap();
        assert!(
            body.is_empty(),
            "HEAD must carry no body ({} bytes)",
            body.len()
        );
    }

    /// Range and conditional requests reach ServeDir intact through the
    /// public layer (ServeDir emits `Last-Modified`, not `ETag`, so an
    /// `If-None-Match` is ignored exactly as on the other roots).
    #[tokio::test]
    async fn dev_public_assets_keep_range_and_conditional_handling() {
        let tree = PublicAssetsTree::new();
        tree.write_public("data.png", b"0123456789");
        let router = tree.router(true);

        let resp = send(
            &router,
            Request::builder()
                .uri("/assets/data.png")
                .header(header::RANGE, "bytes=2-5")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(header_str(&resp, header::CONTENT_RANGE), "bytes 2-5/10");
        assert_eq!(body_string(resp).await, "2345");

        let resp = send(
            &router,
            Request::builder()
                .uri("/assets/data.png")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let last_modified = header_str(&resp, header::LAST_MODIFIED);
        assert!(
            !last_modified.is_empty(),
            "ServeDir must emit Last-Modified"
        );

        let resp = send(
            &router,
            Request::builder()
                .uri("/assets/data.png")
                .header(header::IF_MODIFIED_SINCE, &last_modified)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_MODIFIED);

        let resp = send(
            &router,
            Request::builder()
                .uri("/assets/data.png")
                .header(header::IF_UNMODIFIED_SINCE, "Fri, 09 Aug 1996 14:21:40 GMT")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::PRECONDITION_FAILED);

        let resp = send(
            &router,
            Request::builder()
                .uri("/assets/data.png")
                .header(header::IF_NONE_MATCH, "\"anything\"")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(body_string(resp).await, "0123456789");
    }

    #[tokio::test]
    async fn dev_public_assets_served_under_base_prefix() {
        let tree = PublicAssetsTree::new();
        tree.write_public("x.png", b"based");
        let mut state = tree.state(false);
        state.base_prefix = Some("/foo".to_string());
        let router = build_router(state);
        assert_eq!(
            get(&router, "/foo/assets/x.png").await,
            (StatusCode::OK, "based".to_string())
        );
    }

    #[tokio::test]
    async fn dev_assets_shadow_same_named_public_file() {
        let tree = PublicAssetsTree::new();
        tree.write_dev("logo.png", b"dev");
        tree.write_public("logo.png", b"public");
        assert_eq!(
            get(&tree.router(true), "/assets/logo.png").await,
            (StatusCode::OK, "dev".to_string())
        );
    }

    #[tokio::test]
    async fn dev_live_public_asset_wins_over_stale_dist_copy() {
        let tree = PublicAssetsTree::new();
        tree.write_dist("x.png", b"stale-build-copy");
        tree.write_public("x.png", b"live");
        assert_eq!(
            get(&tree.router(true), "/assets/x.png").await,
            (StatusCode::OK, "live".to_string())
        );
    }

    #[tokio::test]
    async fn dev_public_asset_added_after_boot_is_served() {
        let tree = PublicAssetsTree::new();
        tree.write_public("first.png", b"first");
        let router = tree.router(false);
        assert_eq!(
            get(&router, "/assets/late.png").await.0,
            StatusCode::NOT_FOUND
        );
        tree.write_public("late.png", b"late");
        assert_eq!(
            get(&router, "/assets/late.png").await,
            (StatusCode::OK, "late".to_string())
        );
    }

    /// Deleting a public file 404s without a dist seed (and under a scratch
    /// dir); with a seed that holds a copy, the seed's stale copy answers —
    /// documented, not cleaned up.
    #[tokio::test]
    async fn dev_deleted_public_asset_404s_or_falls_back_to_seed_copy() {
        let tree = PublicAssetsTree::new();
        tree.write_public("gone.png", b"live");
        for dev_dist_seed in [true, false] {
            let router = tree.router(dev_dist_seed);
            assert_eq!(
                get(&router, "/assets/gone.png").await,
                (StatusCode::OK, "live".to_string())
            );
        }
        std::fs::remove_file(tree.public_assets().join("gone.png")).unwrap();
        for dev_dist_seed in [true, false] {
            assert_eq!(
                get(&tree.router(dev_dist_seed), "/assets/gone.png").await.0,
                StatusCode::NOT_FOUND,
                "no seed copy, seed={dev_dist_seed}"
            );
        }

        tree.write_public("seeded.png", b"live");
        tree.write_dist("seeded.png", b"seed-copy");
        let seeded = tree.router(true);
        let scratch = tree.router(false);
        std::fs::remove_file(tree.public_assets().join("seeded.png")).unwrap();
        assert_eq!(
            get(&seeded, "/assets/seeded.png").await,
            (StatusCode::OK, "seed-copy".to_string())
        );
        assert_eq!(
            get(&scratch, "/assets/seeded.png").await.0,
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn dev_public_assets_dir_created_after_boot_is_served() {
        let tree = PublicAssetsTree::new();
        assert!(!tree.public_assets().exists());
        let router = tree.router(false);
        assert_eq!(get(&router, "/assets/x.png").await.0, StatusCode::NOT_FOUND);
        tree.write_public("x.png", b"appeared");
        assert_eq!(
            get(&router, "/assets/x.png").await,
            (StatusCode::OK, "appeared".to_string())
        );
    }

    /// The public layer refuses framework-reserved names (plain and
    /// percent-encoded); dev's own `styles.css` is still served.
    #[tokio::test]
    async fn dev_public_assets_refuse_reserved_names() {
        let tree = PublicAssetsTree::new();
        tree.write_public("styles.css", b"public-css");
        tree.write_public("islands.js", b"public-islands");
        tree.write_public("islands-abc12345.js", b"public-chunk");
        tree.write_public("client/x.js", b"public-client");
        tree.write_public("ok.png", b"ok");
        let router = tree.router(false);
        for uri in [
            "/assets/styles.css",
            "/assets/styles%2Ecss",
            "/assets/islands.js",
            "/assets/islands-abc12345.js",
            "/assets/client/x.js",
            "/assets/client%2Fx.js",
        ] {
            assert_eq!(
                get(&router, uri).await.0,
                StatusCode::NOT_FOUND,
                "{uri} must not be served from public/assets"
            );
        }
        assert_eq!(
            get(&router, "/assets/ok.png").await,
            (StatusCode::OK, "ok".to_string())
        );

        tree.write_dev("styles.css", b"dev-css");
        assert_eq!(
            get(&router, "/assets/styles.css").await,
            (StatusCode::OK, "dev-css".to_string())
        );
        assert_eq!(
            get(&router, "/assets/styles%2Ecss").await,
            (StatusCode::OK, "dev-css".to_string())
        );
    }

    /// The Preview arm is unchanged: it serves `dist/assets/` alone (a
    /// `zfb build` already copied `public/assets/` there) and never reads
    /// `public/assets/` directly.
    #[tokio::test]
    async fn preview_does_not_layer_public_assets() {
        let tree = PublicAssetsTree::new();
        tree.write_public("only-public.png", b"public");
        tree.write_dist("built.png", b"built");
        let mut state = dist_seed_state(
            crate::ServerMode::Preview,
            tree.dist.path(),
            tree.dist.path(),
            None,
            true,
        );
        state.public_root = tree.public.path().to_path_buf();
        let router = build_router(state);
        assert_eq!(
            get(&router, "/assets/only-public.png").await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            get(&router, "/assets/built.png").await,
            (StatusCode::OK, "built".to_string())
        );
    }

    /// Issue #3344 — `dev_dist_seed` has no effect outside Dev: a Preview
    /// server (`html_root == dist_root`, no dev-assets root) serves `dist/`
    /// HTML and assets either way.
    #[tokio::test]
    async fn preview_ignores_dev_dist_seed() {
        use tempfile::TempDir;
        let dist_dir = TempDir::new().unwrap();
        write_prebuilt_dist(dist_dir.path());

        for dev_dist_seed in [true, false] {
            let router = build_router(dist_seed_state(
                crate::ServerMode::Preview,
                dist_dir.path(),
                dist_dir.path(),
                None,
                dev_dist_seed,
            ));
            let (status, body) = get(&router, "/blog/").await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert!(body.contains("prebuilt-dist-seed"), "{body}");
            assert_eq!(
                get(&router, "/assets/styles-abc123.css").await,
                (StatusCode::OK, "seed{}".to_string())
            );
        }
    }

    #[tokio::test]
    async fn serves_page_from_cache() {
        let state = test_state();
        state
            .pages
            .insert("/", "<html><body><h1>home</h1></body></html>")
            .await;
        let router = test_router(state);

        let resp = router
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();

        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_string(resp).await;
        assert!(body.contains("<h1>home</h1>"));
        assert!(body.contains(LIVERELOAD_TAG));
    }

    #[tokio::test]
    async fn serves_nested_page_from_cache() {
        let state = test_state();
        state
            .pages
            .insert("/blog/foo", "<html><body>foo</body></html>")
            .await;
        let router = test_router(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/blog/foo")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_string(resp).await;
        assert!(body.contains("foo"));
        assert!(body.contains(LIVERELOAD_TAG));
    }

    #[tokio::test]
    async fn falls_back_to_index_html_key() {
        let state = test_state();
        state
            .pages
            .insert("/blog/foo/index.html", "<html><body>indexed</body></html>")
            .await;
        let router = test_router(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/blog/foo")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(body_string(resp).await.contains("indexed"));
    }

    #[tokio::test]
    async fn returns_dev_404_for_unknown_path() {
        let state = test_state();
        let router = test_router(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/nope/missing")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let body = body_string(resp).await;
        assert!(body.contains("404"));
        assert!(body.contains(LIVERELOAD_TAG));
    }

    #[tokio::test]
    async fn livereload_websocket_broadcasts_with_base_and_releases_subscribers() {
        use futures_util::StreamExt;
        use std::time::Duration;
        use tokio_tungstenite::{connect_async, tungstenite::Message};

        for prefix in ["", "/foo"] {
            let state = test_state_with_base(prefix);
            let tx = state.broadcast.clone();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let router = test_router(state);
            let server = tokio::spawn(async move {
                axum::serve(listener, router).await.unwrap();
            });
            let mut clients = Vec::new();
            for _ in 0..10 {
                let (client, _) = connect_async(format!("ws://{addr}{prefix}/__zfb/reload/ws"))
                    .await
                    .unwrap();
                clients.push(client);
            }
            assert_eq!(tx.receiver_count(), 10);
            for event in [
                ReloadEvent::Page,
                ReloadEvent::Css,
                ReloadEvent::Islands {
                    component: String::new(),
                    bundle_url: "/assets/islands.js".into(),
                },
            ] {
                tx.send(event.clone()).unwrap();
                for client in &mut clients {
                    let text = tokio::time::timeout(Duration::from_secs(3), async {
                        loop {
                            if let Message::Text(text) = client.next().await.unwrap().unwrap() {
                                break text;
                            }
                        }
                    })
                    .await
                    .unwrap();
                    let payload: serde_json::Value = serde_json::from_str(&text).unwrap();
                    assert_eq!(payload["event"], event.name());
                    assert_eq!(payload["data"], event.data());
                }
            }
            // Drop TCP connections without a close handshake, as a closed tab can do.
            drop(clients);
            tokio::time::timeout(Duration::from_secs(3), async {
                while tx.receiver_count() != 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            server.abort();
            let _ = server.await;
        }
    }

    /// cli-4: the reload channels carry rebuild errors with source
    /// excerpts. A page on another site must not read them: a WebSocket is
    /// not subject to CORS, so a foreign `Origin` is refused before the
    /// upgrade, and the SSE stream grants no CORS access.
    #[tokio::test]
    async fn reload_channels_refuse_a_foreign_origin() {
        fn enforcing_state() -> AppState {
            let mut state = test_state();
            state.host_validation = crate::host_validation::HostValidation::for_bind(
                std::net::IpAddr::from([127, 0, 0, 1]),
                None,
                &[],
                crate::ServerMode::Dev,
            );
            state.dev_errors.set(&ReloadEvent::DevErrors {
                messages: vec!["pages/secret.tsx:1:1 token=abc".into()],
            });
            state
        }
        fn ws_request(origin: Option<&str>) -> Request<Body> {
            let mut builder = Request::builder()
                .uri("/__zfb/reload/ws")
                .header("host", "localhost:3000")
                .header("connection", "upgrade")
                .header("upgrade", "websocket")
                .header("sec-websocket-version", "13")
                .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==");
            if let Some(origin) = origin {
                builder = builder.header("origin", origin);
            }
            builder.body(Body::empty()).unwrap()
        }
        fn sse_request(origin: Option<&str>) -> Request<Body> {
            let mut builder = Request::builder()
                .uri("/__zfb/reload")
                .header("host", "localhost:3000");
            if let Some(origin) = origin {
                builder = builder.header("origin", origin);
            }
            builder.body(Body::empty()).unwrap()
        }
        for origin in [
            "https://evil.example",
            "http://attacker.localhost.evil.example",
            "null",
        ] {
            let response = test_router(enforcing_state())
                .oneshot(ws_request(Some(origin)))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "ws {origin}");
            let response = test_router(enforcing_state())
                .oneshot(sse_request(Some(origin)))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "sse {origin}");
            let body = body_string(response).await;
            assert!(!body.contains("secret"), "{body}");
        }
        // A rebinding Host is refused by the Host layer first.
        let response = test_router(enforcing_state())
            .oneshot(
                Request::builder()
                    .uri("/__zfb/reload")
                    .header("host", "evil.example:3000")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        // Same-origin SSE (no Origin, or the dev origin) opens, without any
        // CORS grant.
        for origin in [None, Some("http://localhost:3000")] {
            let response = test_router(enforcing_state())
                .oneshot(sse_request(origin))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{origin:?}");
            assert!(
                response
                    .headers()
                    .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                    .is_none(),
                "{origin:?}"
            );
        }
        // The dev origin passes the Origin check and reaches the upgrade
        // (which a oneshot request cannot complete).
        let response = test_router(enforcing_state())
            .oneshot(ws_request(Some("http://localhost:3000")))
            .await
            .unwrap();
        assert_ne!(response.status(), StatusCode::FORBIDDEN);
    }

    /// cli-4: `zfb dev --host 0.0.0.0` prints a LAN URL. A page opened there
    /// sends the same address as Host and Origin, which must reach live
    /// reload; any other origin is still judged by `origin_allowed`.
    #[tokio::test]
    async fn reload_channels_accept_the_lan_url_they_were_opened_on() {
        fn lan_state() -> AppState {
            let mut state = test_state();
            state.host_validation = crate::host_validation::HostValidation::for_bind(
                std::net::IpAddr::from([0, 0, 0, 0]),
                None,
                &[],
                crate::ServerMode::Dev,
            );
            state
        }
        fn request(uri: &str, host: &str, origin: &str) -> Request<Body> {
            let mut builder = Request::builder()
                .uri(uri)
                .header("host", host)
                .header("origin", origin);
            if uri.ends_with("/ws") {
                builder = builder
                    .header("connection", "upgrade")
                    .header("upgrade", "websocket")
                    .header("sec-websocket-version", "13")
                    .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==");
            }
            builder.body(Body::empty()).unwrap()
        }
        for uri in ["/__zfb/reload/ws", "/__zfb/reload"] {
            let status = |host: &'static str, origin: &'static str| async move {
                test_router(lan_state())
                    .oneshot(request(uri, host, origin))
                    .await
                    .unwrap()
                    .status()
            };
            assert_ne!(
                status("192.168.1.5:3000", "http://192.168.1.5:3000").await,
                StatusCode::FORBIDDEN,
                "{uri}: same LAN address"
            );
            assert_eq!(
                status("192.168.1.5:3000", "http://192.168.1.9:3000").await,
                StatusCode::FORBIDDEN,
                "{uri}: another LAN address"
            );
            assert_eq!(
                status("192.168.1.5:3000", "http://192.168.1.5:4000").await,
                StatusCode::FORBIDDEN,
                "{uri}: another port is judged by origin_allowed"
            );
            assert_ne!(
                status("192.168.1.5:3000", "http://localhost:4000").await,
                StatusCode::FORBIDDEN,
                "{uri}: origin_allowed still passes a localhost origin"
            );
            assert_eq!(
                status("evil.example:3000", "http://evil.example:3000").await,
                StatusCode::FORBIDDEN,
                "{uri}: a rebinding Host with a matching Origin"
            );
        }
    }

    /// cli-4: a tab that connects while a rebuild failure is open (a reload,
    /// a new tab) is sent it first, over both channels; once cleared it is
    /// not.
    #[tokio::test]
    async fn reload_channels_send_the_open_failures_first() {
        use futures_util::StreamExt;
        use std::time::Duration;
        use tokio_tungstenite::{connect_async, tungstenite::Message};

        let state = test_state();
        let errors = state.dev_errors.clone();
        let open = ReloadEvent::DevErrors {
            messages: vec!["styles/global.css:1:1: <missing> & \"x\"".into()],
        };
        errors.set(&open);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = test_router(state);
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });

        let (mut client, _) = connect_async(format!("ws://{addr}/__zfb/reload/ws"))
            .await
            .unwrap();
        let text = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Message::Text(text) = client.next().await.unwrap().unwrap() {
                    break text;
                }
            }
        })
        .await
        .unwrap();
        let payload: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(payload["event"], "error");
        assert_eq!(payload["data"], open.data());

        let sse = reqwest::Client::new()
            .get(format!("http://{addr}/__zfb/reload"))
            .send()
            .await
            .unwrap();
        let mut stream = sse.bytes_stream();
        let first = tokio::time::timeout(Duration::from_secs(3), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let first = String::from_utf8_lossy(&first).into_owned();
        assert!(first.starts_with("event: error\n"), "{first:?}");

        errors.set(&ReloadEvent::DevErrorsCleared);
        let (mut client, _) = connect_async(format!("ws://{addr}/__zfb/reload/ws"))
            .await
            .unwrap();
        let nothing = tokio::time::timeout(Duration::from_millis(300), async {
            loop {
                if let Message::Text(text) = client.next().await.unwrap().unwrap() {
                    break text;
                }
            }
        })
        .await;
        assert!(
            nothing.is_err(),
            "a cleared failure must not be replayed: {nothing:?}"
        );
        server.abort();
        let _ = server.await;
    }

    #[tokio::test]
    async fn livereload_websocket_is_dev_only() {
        for mode in [crate::ServerMode::Preview, crate::ServerMode::Embed] {
            let mut state = test_state();
            state.mode = mode;
            let response = test_router(state)
                .oneshot(
                    Request::builder()
                        .uri("/__zfb/reload/ws")
                        .header("connection", "upgrade")
                        .header("upgrade", "websocket")
                        .header("sec-websocket-version", "13")
                        .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
        }
    }

    #[tokio::test]
    async fn livereload_js_endpoint_serves_script() {
        let state = test_state();
        let router = test_router(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/__zfb/livereload.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert!(
            ct.starts_with("application/javascript"),
            "unexpected content-type: {ct}"
        );

        let cc = resp
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert_eq!(cc, "no-store");

        let body = body_string(resp).await;
        assert!(body.contains("WebSocket"));
        // The unprefixed literal survives only as the no-currentScript
        // fallback (issue #1027): the stream URL is derived from the
        // script tag's own src so a `base`-prefixed dev server connects
        // to <base>/__zfb/reload instead of 404ing on the bare path.
        assert!(body.contains("/__zfb/reload"));
        assert!(
            body.contains("document.currentScript"),
            "served livereload.js must derive the reload URL from its \
             own script src (base-prefix awareness)"
        );
    }

    #[tokio::test]
    async fn html_responses_are_cache_busted() {
        let state = test_state();
        state
            .pages
            .insert("/x", "<html><body>x</body></html>")
            .await;
        let router = test_router(state);

        let resp = router
            .oneshot(Request::builder().uri("/x").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let cc = resp
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert_eq!(cc, "no-store");
    }

    #[test]
    fn lookup_keys_root() {
        assert_eq!(
            lookup_keys(""),
            vec!["/".to_string(), "/index.html".to_string()]
        );
    }

    #[test]
    fn lookup_keys_simple_path() {
        let out = lookup_keys("blog/foo");
        assert_eq!(out[0], "/blog/foo");
        assert_eq!(out[1], "/blog/foo/index.html");
        assert_eq!(out[2], "/blog/foo/");
    }

    #[test]
    fn lookup_keys_trailing_slash_request() {
        let out = lookup_keys("blog/foo/");
        assert_eq!(out[0], "/blog/foo");
        assert_eq!(out[1], "/blog/foo/index.html");
        assert_eq!(out[2], "/blog/foo/");
    }

    // ---- non-HTML page content-type (Sub 49) -----------------------------

    #[test]
    fn content_type_for_extension_known() {
        assert_eq!(
            content_type_for_extension("html"),
            "text/html; charset=utf-8"
        );
        assert_eq!(content_type_for_extension("xml"), "application/xml");
        assert_eq!(content_type_for_extension("rss"), "application/rss+xml");
        assert_eq!(content_type_for_extension("json"), "application/json");
        assert_eq!(
            content_type_for_extension("txt"),
            "text/plain; charset=utf-8"
        );
    }

    #[test]
    fn content_type_for_extension_unknown_falls_back_to_octet_stream() {
        // Unknown extensions get a generic binary content-type so a
        // browser doesn't sniff them as HTML and execute scripts.
        assert_eq!(
            content_type_for_extension("weird"),
            "application/octet-stream",
        );
    }

    #[test]
    fn content_type_for_extension_known_binary_types() {
        assert_eq!(content_type_for_extension("pdf"), "application/pdf");
        assert_eq!(content_type_for_extension("png"), "image/png");
        assert_eq!(content_type_for_extension("jpg"), "image/jpeg");
        assert_eq!(content_type_for_extension("svg"), "image/svg+xml");
        assert_eq!(content_type_for_extension("wasm"), "application/wasm");
    }

    // ---- canonical content-type table -----------------------------------
    #[test]
    fn content_type_for_extension_matches_canonical_table() {
        let cases: &[(&str, &str)] = &[
            ("html", "text/html; charset=utf-8"),
            ("htm", "text/html; charset=utf-8"),
            ("xml", "application/xml"),
            ("rss", "application/rss+xml"),
            ("atom", "application/atom+xml"),
            ("json", "application/json"),
            ("map", "application/json"),
            ("webmanifest", "application/manifest+json"),
            ("txt", "text/plain; charset=utf-8"),
            ("css", "text/css; charset=utf-8"),
            ("js", "application/javascript; charset=utf-8"),
            ("mjs", "application/javascript; charset=utf-8"),
            ("cjs", "application/javascript; charset=utf-8"),
            ("wasm", "application/wasm"),
            ("svg", "image/svg+xml"),
            ("png", "image/png"),
            ("jpg", "image/jpeg"),
            ("jpeg", "image/jpeg"),
            ("pdf", "application/pdf"),
        ];
        for (ext, expected) in cases {
            assert_eq!(
                content_type_for_extension(ext),
                *expected,
                "content_type_for_extension({ext:?}) should match the canonical table"
            );
        }
    }

    #[test]
    fn resolve_content_type_uses_override_first() {
        let entry = CachedPage {
            body: b"<rss/>".to_vec(),
            content_type: Some("application/rss+xml".into()),
        };
        // URL says `.xml`, but the override (`application/rss+xml`)
        // wins per the precedence rule.
        assert_eq!(
            resolve_content_type(&entry, "/feed.xml"),
            "application/rss+xml"
        );
    }

    #[test]
    fn resolve_content_type_falls_back_to_url_extension() {
        let entry = CachedPage {
            body: b"<urlset/>".to_vec(),
            content_type: None,
        };
        assert_eq!(
            resolve_content_type(&entry, "/sitemap.xml"),
            "application/xml"
        );
        assert_eq!(
            resolve_content_type(&entry, "/llms.txt"),
            "text/plain; charset=utf-8"
        );
    }

    #[test]
    fn resolve_content_type_html_default_for_extensionless() {
        let entry = CachedPage {
            body: b"<p>x</p>".to_vec(),
            content_type: None,
        };
        // No extension on the URL → HTML default.
        assert_eq!(
            resolve_content_type(&entry, "/about"),
            "text/html; charset=utf-8"
        );
        assert_eq!(
            resolve_content_type(&entry, "/"),
            "text/html; charset=utf-8"
        );
    }

    #[tokio::test]
    async fn serves_xml_with_correct_content_type_and_no_livereload() {
        let state = test_state();
        // sitemap.xml.tsx → cache key /sitemap.xml; URL-extension
        // derivation produces application/xml.
        state
            .pages
            .insert("/sitemap.xml", "<urlset></urlset>")
            .await;
        let router = test_router(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/sitemap.xml")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert_eq!(ct, "application/xml");

        // Crucial: non-HTML responses must NOT have the live-reload
        // <script> injected — it would corrupt XML parsers.
        let body = body_string(resp).await;
        assert!(body.contains("<urlset>"));
        assert!(!body.contains(LIVERELOAD_TAG));
    }

    #[tokio::test]
    async fn frontmatter_content_type_override_wins_over_url_extension() {
        let state = test_state();
        // Page is at `/feed.xml` but its frontmatter sets
        // contentType = "application/rss+xml". The override beats
        // the URL-extension derivation.
        state
            .pages
            .insert_with_content_type(
                "/feed.xml",
                "<rss></rss>",
                Some("application/rss+xml".into()),
            )
            .await;
        let router = test_router(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/feed.xml")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert_eq!(ct, "application/rss+xml");
    }

    #[tokio::test]
    async fn html_pages_still_get_livereload_injected() {
        let state = test_state();
        state
            .pages
            .insert("/about", "<html><body>x</body></html>")
            .await;
        let router = test_router(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/about")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_string(resp).await;
        assert!(body.contains(LIVERELOAD_TAG));
    }

    // -------------------------------------------------------------------
    // Issue #494 / #498 — dev-mode CSS `<link>` injection
    // -------------------------------------------------------------------
    //
    // Mirror of the islands-injection acceptance criterion: the page
    // handler must splice a `<link rel="stylesheet">` into `<head>` when
    // `AppState.css_bundle_url` carries a URL.  Two cases:
    //   1. `css_bundle_url == Some(url)` → link tag present in `<head>`.
    //   2. `css_bundle_url == None` → no link tag injected.
    // A combined case also verifies that CSS and islands co-exist when
    // both handles are seeded.

    fn make_css_bundle_url(url: &str) -> crate::CssBundleUrl {
        Arc::new(std::sync::RwLock::new(Some(url.to_string())))
    }

    fn make_islands_bundle_url(url: &str) -> crate::IslandsBundleUrl {
        Arc::new(std::sync::RwLock::new(
            crate::DevPublicationState::from_islands_url(Some(url.to_string())),
        ))
    }

    #[tokio::test]
    async fn css_link_injected_into_head_when_handle_seeded() {
        let (tx, _rx) = broadcast::channel::<ReloadEvent>(16);
        let dist = std::env::temp_dir().join("zfb-test-dist");
        let state = AppState {
            mode: crate::ServerMode::Dev,
            pages: PageCache::new(),
            broadcast: tx,
            dev_errors: Default::default(),
            plugins: None,
            injected_routes: None,
            ssr_routes: None,
            embed_handlers: None,
            dist_root: dist.clone(),
            html_root: dist,
            public_root: std::env::temp_dir().join("zfb-test-public"),
            base_prefix: None,
            trailing_slash: false,
            islands_bundle_url: None,
            css_bundle_url: Some(make_css_bundle_url("/assets/styles.css")),
            host_validation: crate::host_validation::HostValidation::disabled(),
            render_on_request_hook: None,
            dev_route_diagnostics: None,
            redirects: None,
            canonical_html_root: None,
            canonical_dist_root: None,
            dev_assets_root: None,
            dev_dist_seed: true,
            canonical_public_root: None,
        };
        // HTML must include <head></head> so inject_prod_head_assets has an anchor.
        state
            .pages
            .insert("/", "<html><head></head><body><p>hello</p></body></html>")
            .await;
        let router = test_router(state);

        let resp = router
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_string(resp).await;
        assert!(
            body.contains("<link rel=\"stylesheet\" href=\"/assets/styles.css\">"),
            "expected css link tag in response body; got:\n{body}",
        );
        // Livereload script must also still be present.
        assert!(body.contains(LIVERELOAD_TAG));
    }

    /// Issue #5110: a hand-written `public/*.html` file is served verbatim
    /// by `zfb build` / preview, so dev must not splice the generated
    /// stylesheet (or islands) into it — only the livereload tag.
    #[tokio::test]
    async fn css_link_not_injected_into_public_html_file() {
        let (tx, _rx) = broadcast::channel::<ReloadEvent>(16);
        let dist = tempfile::tempdir().unwrap();
        let public = tempfile::tempdir().unwrap();
        let authored =
            "<html><head><title>hand</title></head><body><p>HAND-WRITTEN</p></body></html>";
        std::fs::write(public.path().join("hand.html"), authored).unwrap();
        let state = AppState {
            mode: crate::ServerMode::Dev,
            pages: PageCache::new(),
            broadcast: tx,
            dev_errors: Default::default(),
            plugins: None,
            injected_routes: None,
            ssr_routes: None,
            embed_handlers: None,
            dist_root: dist.path().to_path_buf(),
            html_root: dist.path().to_path_buf(),
            public_root: public.path().to_path_buf(),
            base_prefix: None,
            trailing_slash: false,
            islands_bundle_url: Some(make_islands_bundle_url("/assets/islands.js")),
            css_bundle_url: Some(make_css_bundle_url("/assets/styles.css")),
            host_validation: crate::host_validation::HostValidation::disabled(),
            render_on_request_hook: None,
            dev_route_diagnostics: None,
            redirects: None,
            canonical_html_root: None,
            canonical_dist_root: None,
            dev_assets_root: None,
            dev_dist_seed: true,
            canonical_public_root: None,
        };
        let router = test_router(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/hand.html")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_string(resp).await;
        assert!(
            !body.contains("stylesheet") && !body.contains("/assets/islands.js"),
            "public HTML must not get generated head assets; got:\n{body}",
        );
        assert!(body.contains("HAND-WRITTEN"));
        assert!(body.contains(LIVERELOAD_TAG));
    }

    // `zfb build` copies `public/*.html` verbatim (no `base` rewrite, no
    // doctype), so dev must serve the same bytes plus only the livereload tag.
    #[tokio::test]
    async fn public_html_under_base_keeps_authored_links_and_doctype() {
        let public = tempfile::tempdir().unwrap();
        let authored = "<html><head><title>hand</title></head><body>\
            <a href=\"/about/\">about</a><img src=\"/logo.svg\" \
            srcset=\"/logo-2x.svg 2x\"></body></html>";
        std::fs::write(public.path().join("plain.html"), authored).unwrap();
        let mut state = test_state_with_base("/sub");
        state.public_root = public.path().to_path_buf();
        let router = test_router(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/sub/plain.html")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_string(resp).await;
        assert!(
            body.contains("href=\"/about/\"")
                && body.contains("src=\"/logo.svg\"")
                && body.contains("srcset=\"/logo-2x.svg 2x\"")
                && !body.contains("/sub/about/")
                && !body.contains("/sub/logo"),
            "public HTML links must stay as authored; got:\n{body}",
        );
        assert!(
            body.starts_with("<html>"),
            "public HTML must not gain a doctype; got:\n{body}",
        );
        assert!(
            body.contains("/sub/__zfb/livereload.js"),
            "livereload must still be injected under the base; got:\n{body}",
        );
    }

    #[tokio::test]
    async fn css_link_absent_when_handle_is_none() {
        let state = test_state();
        state
            .pages
            .insert("/", "<html><head></head><body><p>hello</p></body></html>")
            .await;
        let router = test_router(state);

        let resp = router
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_string(resp).await;
        assert!(
            !body.contains("stylesheet"),
            "expected no stylesheet link when css_bundle_url is None; got:\n{body}",
        );
    }

    #[tokio::test]
    async fn css_and_islands_both_injected_when_both_handles_seeded() {
        let (tx, _rx) = broadcast::channel::<ReloadEvent>(16);
        let dist = std::env::temp_dir().join("zfb-test-dist");
        let state = AppState {
            mode: crate::ServerMode::Dev,
            pages: PageCache::new(),
            broadcast: tx,
            dev_errors: Default::default(),
            plugins: None,
            injected_routes: None,
            ssr_routes: None,
            embed_handlers: None,
            dist_root: dist.clone(),
            html_root: dist,
            public_root: std::env::temp_dir().join("zfb-test-public"),
            base_prefix: None,
            trailing_slash: false,
            islands_bundle_url: Some(make_islands_bundle_url("/assets/islands.js")),
            css_bundle_url: Some(make_css_bundle_url("/assets/styles.css")),
            host_validation: crate::host_validation::HostValidation::disabled(),
            render_on_request_hook: None,
            dev_route_diagnostics: None,
            redirects: None,
            canonical_html_root: None,
            canonical_dist_root: None,
            dev_assets_root: None,
            dev_dist_seed: true,
            canonical_public_root: None,
        };
        state
            .pages
            .insert("/", "<html><head></head><body><p>hello</p></body></html>")
            .await;
        let router = test_router(state);

        let resp = router
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_string(resp).await;
        assert!(
            body.contains("<link rel=\"stylesheet\" href=\"/assets/styles.css\">"),
            "expected css link tag; got:\n{body}",
        );
        assert!(
            body.contains("<script type=\"module\" src=\"/assets/islands.js\">"),
            "expected islands script tag; got:\n{body}",
        );
        assert!(body.contains(LIVERELOAD_TAG));
    }

    #[tokio::test]
    async fn css_link_not_injected_in_preview_mode() {
        let (tx, _rx) = broadcast::channel::<ReloadEvent>(16);
        let dist = std::env::temp_dir().join("zfb-test-dist");
        let state = AppState {
            mode: crate::ServerMode::Preview,
            pages: PageCache::new(),
            broadcast: tx,
            dev_errors: Default::default(),
            plugins: None,
            injected_routes: None,
            ssr_routes: None,
            embed_handlers: None,
            dist_root: dist.clone(),
            html_root: dist,
            public_root: std::env::temp_dir().join("zfb-test-public"),
            base_prefix: None,
            trailing_slash: false,
            islands_bundle_url: None,
            css_bundle_url: Some(make_css_bundle_url("/assets/styles.css")),
            host_validation: crate::host_validation::HostValidation::disabled(),
            render_on_request_hook: None,
            dev_route_diagnostics: None,
            redirects: None,
            canonical_html_root: None,
            canonical_dist_root: None,
            dev_assets_root: None,
            dev_dist_seed: true,
            canonical_public_root: None,
        };
        state
            .pages
            .insert("/", "<html><head></head><body><p>hello</p></body></html>")
            .await;
        let router = test_router(state);

        let resp = router
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_string(resp).await;
        assert!(
            !body.contains("stylesheet"),
            "expected no stylesheet link in Preview mode; got:\n{body}",
        );
    }

    // -------------------------------------------------------------------
    // Issue #230 — devMiddleware accepts every HTTP method
    // -------------------------------------------------------------------
    //
    // The legacy router only accepted GET/HEAD on the page-renderer
    // mounts, which meant a plugin's `/api/echo` POST handler never
    // ran — axum returned 405 before the plugin layer was reached. The
    // tests below exercise the new policy:
    //
    // - User-registered devMiddleware paths receive every method, with
    //   `req.method`, `req.headers`, and `req.body` propagated.
    // - Built-in routes (`/__zfb/livereload.js`, `/__zfb/reload`) keep
    //   their GET-only semantics so a stray POST cannot reach
    //   dev-server infrastructure.
    // - Non-GET requests that hit the page-cache fallback (no plugin
    //   match, or plugin returned `Passthrough`) get a deterministic
    //   `405 Allow: GET, HEAD` instead of a confused 404.

    /// Recording dispatcher: stores the last [`PluginRequest`] it saw
    /// and returns whatever the test asks for.
    struct RecordingDispatcher {
        last: tokio::sync::Mutex<Option<PluginRequest>>,
        outcome: PluginDispatchOutcome,
    }

    #[async_trait::async_trait]
    impl crate::plugin_middleware::DevMiddlewareDispatcher for RecordingDispatcher {
        async fn dispatch(
            &self,
            _id: &str,
            request: PluginRequest,
        ) -> Result<PluginDispatchOutcome, crate::plugin_middleware::PluginDispatchError> {
            *self.last.lock().await = Some(request);
            Ok(self.outcome.clone())
        }
    }

    fn echo_response() -> PluginDispatchOutcome {
        let headers = vec![("content-type".to_string(), "application/json".to_string())];
        PluginDispatchOutcome::Response(crate::plugin_middleware::PluginResponse {
            status: 200,
            headers,
            body: "{\"ok\":true}".to_string(),
            body_encoding: PluginResponseEncoding::Utf8,
        })
    }

    fn plugin_html_response() -> PluginDispatchOutcome {
        PluginDispatchOutcome::Response(crate::plugin_middleware::PluginResponse {
            status: 200,
            headers: vec![
                ("content-type".to_string(), "text/html".to_string()),
                ("x-zfb-dev-generation".to_string(), "999".to_string()),
                ("x-zfb-dev-ready".to_string(), "false".to_string()),
                (
                    DEV_DOCUMENT_SOURCE_HEADER.to_string(),
                    "dist-seed".to_string(),
                ),
            ],
            body: "<html><body>plugin</body></html>".to_string(),
            body_encoding: PluginResponseEncoding::Utf8,
        })
    }

    fn state_with_dispatcher(dispatcher: Arc<RecordingDispatcher>, path: &str) -> AppState {
        let (tx, _rx) = broadcast::channel::<ReloadEvent>(16);
        let set = DevMiddlewareSet {
            registrations: Arc::new(vec![PluginRegistration {
                path: path.to_string(),
                handler_id: "h1".to_string(),
                plugin: "test".to_string(),
            }]),
            dispatcher: dispatcher.clone()
                as Arc<dyn crate::plugin_middleware::DevMiddlewareDispatcher>,
        };
        let dist = std::env::temp_dir().join("zfb-test-dist");
        AppState {
            mode: crate::ServerMode::Dev,
            pages: PageCache::new(),
            broadcast: tx,
            dev_errors: Default::default(),
            plugins: Some(set),
            injected_routes: None,
            ssr_routes: None,
            embed_handlers: None,
            dist_root: dist.clone(),
            html_root: dist,
            public_root: std::env::temp_dir().join("zfb-test-public"),
            base_prefix: None,
            trailing_slash: false,
            islands_bundle_url: None,
            css_bundle_url: None,
            host_validation: crate::host_validation::HostValidation::disabled(),
            render_on_request_hook: None,
            dev_route_diagnostics: None,
            redirects: None,
            canonical_html_root: None,
            canonical_dist_root: None,
            dev_assets_root: None,
            dev_dist_seed: true,
            canonical_public_root: None,
        }
    }

    #[tokio::test]
    async fn plugin_handler_receives_post_request() {
        let dispatcher = Arc::new(RecordingDispatcher {
            last: tokio::sync::Mutex::new(None),
            outcome: echo_response(),
        });
        let state = state_with_dispatcher(dispatcher.clone(), "/api/echo");
        let router = test_router(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/echo")
                    .header("content-type", "application/json")
                    .body(Body::from("{\"x\":1}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(resp.headers().get("x-zfb-dev-generation").is_none());
        assert!(resp.headers().get("x-zfb-dev-ready").is_none());

        let captured = dispatcher
            .last
            .lock()
            .await
            .clone()
            .expect("plugin should have been dispatched");
        assert_eq!(captured.method, "POST");
        assert_eq!(captured.url, "/api/echo");
        assert_eq!(captured.body.as_deref(), Some("{\"x\":1}"));
        assert_eq!(
            captured.headers.get("content-type").map(String::as_str),
            Some("application/json"),
        );
    }

    #[tokio::test]
    async fn plugin_html_cannot_override_dev_readiness_headers() {
        let dispatcher = Arc::new(RecordingDispatcher {
            last: tokio::sync::Mutex::new(None),
            outcome: plugin_html_response(),
        });
        let mut state = state_with_dispatcher(dispatcher, "/plugin-html");
        state.islands_bundle_url = Some(Arc::new(RwLock::new(
            crate::DevPublicationState::from_islands_url(None),
        )));

        let response = test_router(state)
            .oneshot(
                Request::builder()
                    .uri("/plugin-html")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert_dev_publication_headers(&response, "0", "true");
        assert!(!response.headers().contains_key(DEV_DOCUMENT_SOURCE_HEADER));
    }

    #[tokio::test]
    async fn plugin_generated_html_error_publishes_dev_readiness_headers() {
        let dispatcher = Arc::new(RecordingDispatcher {
            last: tokio::sync::Mutex::new(None),
            outcome: PluginDispatchOutcome::Response(crate::plugin_middleware::PluginResponse {
                status: 200,
                headers: vec![("content-type".to_string(), "text/html".to_string())],
                body: "not valid base64".to_string(),
                body_encoding: PluginResponseEncoding::Base64,
            }),
        });
        let state = state_with_dispatcher(dispatcher, "/plugin-error");

        let response = test_router(state)
            .oneshot(
                Request::builder()
                    .uri("/plugin-error")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_dev_publication_headers(&response, "0", "false");
    }

    #[tokio::test]
    async fn successful_plugin_html_omits_dev_headers_in_preview() {
        let dispatcher = Arc::new(RecordingDispatcher {
            last: tokio::sync::Mutex::new(None),
            outcome: plugin_html_response(),
        });
        let mut state = state_with_dispatcher(dispatcher, "/plugin-html");
        state.mode = crate::ServerMode::Preview;
        state.islands_bundle_url = Some(Arc::new(RwLock::new(
            crate::DevPublicationState::from_islands_url(None),
        )));

        let response = test_router(state)
            .oneshot(
                Request::builder()
                    .uri("/plugin-html")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().get("x-zfb-dev-generation").is_none());
        assert!(response.headers().get("x-zfb-dev-ready").is_none());
    }

    #[tokio::test]
    async fn plugin_handler_receives_put_and_delete() {
        for method in ["PUT", "DELETE", "PATCH"] {
            let dispatcher = Arc::new(RecordingDispatcher {
                last: tokio::sync::Mutex::new(None),
                outcome: echo_response(),
            });
            let state = state_with_dispatcher(dispatcher.clone(), "/api/echo");
            let router = test_router(state);

            let resp = router
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri("/api/echo")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::OK,
                "method {method} should reach plugin handler"
            );
            let captured = dispatcher.last.lock().await.clone().unwrap();
            assert_eq!(captured.method, method);
        }
    }

    #[tokio::test]
    async fn plugin_handler_still_works_for_get() {
        // Regression: switching to `any(...)` must not break the
        // pre-existing GET path.
        let dispatcher = Arc::new(RecordingDispatcher {
            last: tokio::sync::Mutex::new(None),
            outcome: echo_response(),
        });
        let state = state_with_dispatcher(dispatcher.clone(), "/api/echo");
        let router = test_router(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/api/echo")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let captured = dispatcher.last.lock().await.clone().unwrap();
        assert_eq!(captured.method, "GET");
    }

    #[tokio::test]
    async fn post_to_built_in_livereload_js_still_returns_405() {
        // Built-in route is registered with `get(...)`; axum returns
        // 405 with `Allow: GET, HEAD` for any other method. This is
        // the exact CSRF-relevant guarantee the issue calls out:
        // do NOT loosen built-in routes when broadening user-registered
        // devMiddleware prefixes.
        let state = test_state();
        let router = test_router(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/__zfb/livereload.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
        let allow = resp
            .headers()
            .get(header::ALLOW)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default();
        assert!(
            allow.to_ascii_uppercase().contains("GET"),
            "Allow header missing GET: {allow:?}"
        );
    }

    #[tokio::test]
    async fn post_to_built_in_livereload_sse_still_returns_405() {
        // Same as above, for the SSE endpoint.
        let state = test_state();
        let router = test_router(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/__zfb/reload")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    #[tokio::test]
    async fn post_to_unregistered_path_returns_405() {
        // A POST that does not match any plugin registration must NOT
        // be silently treated as a page lookup. Returning a clear 405
        // makes the dev-server method policy obvious to plugin authors
        // who forgot to register the path they're posting to.
        let state = test_state();
        let router = test_router(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/some/random/path")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
        let allow = resp
            .headers()
            .get(header::ALLOW)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert!(allow.contains("GET"), "Allow header missing GET: {allow}");
        assert!(allow.contains("HEAD"), "Allow header missing HEAD: {allow}");
    }

    #[tokio::test]
    async fn plugin_passthrough_on_post_returns_405() {
        // When a plugin is registered on a path but returns
        // Passthrough, the page-cache fallback should NOT be used for
        // non-GET methods (the cache is GET-only). 405 keeps the
        // method policy consistent.
        let dispatcher = Arc::new(RecordingDispatcher {
            last: tokio::sync::Mutex::new(None),
            outcome: PluginDispatchOutcome::Passthrough,
        });
        let state = state_with_dispatcher(dispatcher.clone(), "/api/echo");
        let router = test_router(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/echo")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
        // Plugin WAS invoked and chose to pass.
        assert!(dispatcher.last.lock().await.is_some());
    }

    #[tokio::test]
    async fn plugin_passthrough_on_get_falls_back_to_page_cache() {
        // Regression: Passthrough on GET must still let the page cache
        // serve the URL.
        let dispatcher = Arc::new(RecordingDispatcher {
            last: tokio::sync::Mutex::new(None),
            outcome: PluginDispatchOutcome::Passthrough,
        });
        let state = state_with_dispatcher(dispatcher.clone(), "/maybe");
        state
            .pages
            .insert("/maybe", "<html><body>cached</body></html>")
            .await;
        let router = test_router(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/maybe")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_string(resp).await;
        assert!(body.contains("cached"), "body: {body}");
    }

    // ---- base prefix mounting (issue #229) -------------------------------
    //
    // The router-level fixture is identical to `test_router` except it
    // builds the AppState with `base_prefix: Some("/foo")`. With the
    // prefix set, every dev-server route (pages, livereload script,
    // SSE endpoint) must mount under `/foo/...`; bare unprefixed
    // requests must be redirected (for `/`) or return the
    // base-aware 404 hint.

    fn test_router_with_base(state: AppState) -> Router {
        build_router(state)
    }

    #[tokio::test]
    async fn base_prefix_serves_root_page_under_prefix() {
        let state = test_state_with_base("/foo");
        state
            .pages
            .insert("/", "<html><body><h1>home</h1></body></html>")
            .await;
        let router = test_router_with_base(state);

        let resp = router
            .oneshot(Request::builder().uri("/foo/").body(Body::empty()).unwrap())
            .await
            .unwrap();

        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_string(resp).await;
        assert!(body.contains("<h1>home</h1>"), "body: {body}");
        // The injected livereload script must point at the prefixed URL
        // (otherwise the browser hits /__zfb/livereload.js and 404s).
        assert!(
            body.contains("<script src=\"/foo/__zfb/livereload.js\"></script>"),
            "expected prefixed livereload tag, body: {body}"
        );
    }

    #[tokio::test]
    async fn base_prefix_serves_nested_page_under_prefix() {
        let state = test_state_with_base("/foo");
        state
            .pages
            .insert("/about", "<html><body>about</body></html>")
            .await;
        let router = test_router_with_base(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/foo/about")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_string(resp).await;
        assert!(body.contains("about"), "body: {body}");
        assert!(
            body.contains("<script src=\"/foo/__zfb/livereload.js\"></script>"),
            "expected prefixed livereload tag, body: {body}"
        );
    }

    #[tokio::test]
    async fn base_prefix_redirects_bare_root_to_prefix() {
        let state = test_state_with_base("/foo");
        // No page inserted — the redirect happens before any page
        // lookup and doesn't depend on the cache.
        let router = test_router_with_base(state);

        let resp = router
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();

        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        let location = resp
            .headers()
            .get(header::LOCATION)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert_eq!(
            location, "/foo/",
            "expected redirect to /foo/, got {location}"
        );
    }

    #[tokio::test]
    async fn base_prefix_redirects_bare_root_with_query_to_prefix() {
        // GET /?x=1 must redirect to /foo/?x=1 — the query string must
        // be preserved so shareable URLs (e.g. /?c=1a) survive the
        // base-prefix redirect without silently losing their params.
        let state = test_state_with_base("/foo");
        let router = test_router_with_base(state);

        let resp = router
            .oneshot(Request::builder().uri("/?x=1").body(Body::empty()).unwrap())
            .await
            .unwrap();

        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        let location = resp
            .headers()
            .get(header::LOCATION)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert_eq!(
            location, "/foo/?x=1",
            "query string must be carried through the bare-root redirect (got {location:?})"
        );
    }

    #[tokio::test]
    async fn base_prefix_does_not_redirect_prefix_root_to_itself() {
        // The redirect-loop avoidance the issue's review explicitly
        // calls out: GET /foo/ must serve the home page directly, not
        // 302 back to itself.
        let state = test_state_with_base("/foo");
        state
            .pages
            .insert("/", "<html><body><h1>home</h1></body></html>")
            .await;
        let router = test_router_with_base(state);

        let resp = router
            .oneshot(Request::builder().uri("/foo/").body(Body::empty()).unwrap())
            .await
            .unwrap();

        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "GET /foo/ must serve, not redirect"
        );
    }

    #[tokio::test]
    async fn base_prefix_serves_livereload_js_under_prefix() {
        let state = test_state_with_base("/foo");
        let router = test_router_with_base(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/foo/__zfb/livereload.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert!(
            ct.starts_with("application/javascript"),
            "unexpected content-type: {ct}"
        );
        let body = body_string(resp).await;
        assert!(body.contains("WebSocket"), "body missing WebSocket");
    }

    #[tokio::test]
    async fn base_prefix_returns_hinted_404_for_unprefixed_path() {
        let state = test_state_with_base("/foo");
        let router = test_router_with_base(state);

        // Asset request without the base prefix — the typical
        // "stale HTML referenced /assets/main.css instead of
        // /foo/assets/main.css" case. The dev server returns a 404
        // pointing at the configured base.
        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/assets/main.css")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let body = body_string(resp).await;
        assert!(
            body.contains("/foo"),
            "expected 404 body to mention the configured base, body: {body}"
        );
    }

    #[tokio::test]
    async fn base_prefix_unknown_prefixed_path_uses_dev_404() {
        // A request UNDER the base prefix that doesn't match the page
        // cache should still get the regular dev-mode 404 body (which
        // is the page-cache miss path) — not the "outside base" hint.
        let state = test_state_with_base("/foo");
        let router = test_router_with_base(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/foo/missing")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let body = body_string(resp).await;
        assert!(
            body.contains("page not in cache"),
            "expected dev-mode 404 body, got: {body}"
        );
        // Even the 404 page should carry the prefixed livereload tag
        // so the page upgrades automatically once the route lands.
        assert!(
            body.contains("<script src=\"/foo/__zfb/livereload.js\"></script>"),
            "expected prefixed livereload tag in 404, got: {body}"
        );
    }

    /// Issue #2003 — the empirical half of the "canonical path form"
    /// decision row.
    ///
    /// [`crate::rewrite_prewarm::prewarm_rewrite_targets`] reuses this
    /// module's own normalization functions, which makes a spelling
    /// divergence impossible *by construction*. This test proves the
    /// consequence that actually matters, *behaviourally*: seed the page
    /// cache using NOTHING but the keys that helper emits, then drive a real
    /// `_redirects` `200` rewrite through the real router. A near-miss
    /// spelling — the failure mode the whole sub-issue is about, because it
    /// looks like it works — would 404 here instead of 200.
    ///
    /// `test_state`'s `html_root` / `public_root` point at paths that do not
    /// exist, so the PageCache leg is the ONLY leg that can produce a 200:
    /// a pass could not come from disk by accident.
    ///
    /// The percent-encoded case is the load-bearing one. A pure-ASCII target
    /// cannot falsify this — decoded and canonical forms coincide there, so
    /// almost any plausible spelling would pass.
    #[tokio::test]
    async fn prewarm_keys_are_what_the_live_rewrite_waterfall_serves_from() {
        for (rules, alias_uri, marker) in [
            ("/alias /target 200\n", "/alias", "PREWARM_PLAIN_MARKER"),
            (
                "/alias-encoded /posts/caf%C3%A9 200\n",
                "/alias-encoded",
                "PREWARM_ENCODED_MARKER",
            ),
            (
                "/alias-query /queried?flavor=vanilla 200\n",
                "/alias-query",
                "PREWARM_QUERY_MARKER",
            ),
        ] {
            let parsed = Redirects::parse(rules);
            let plan = crate::rewrite_prewarm::prewarm_rewrite_targets(&parsed, None);
            assert_eq!(plan.targets.len(), 1, "fixture enumerates one target");

            let mut state = test_state();
            state.redirects = Some(Arc::new(RwLock::new(parsed)));
            // The ONLY thing seeded is the key the enumerator produced.
            state
                .pages
                .insert(
                    &plan.targets[0].lookup_keys[0],
                    &format!("<html><body>{marker}</body></html>"),
                )
                .await;

            let resp = test_router(state)
                .oneshot(
                    Request::builder()
                        .uri(alias_uri)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::OK,
                "{alias_uri}: rewrite must resolve from the pre-warm key"
            );
            let body = body_string(resp).await;
            assert!(
                body.contains(marker),
                "{alias_uri}: served body must be the pre-warmed target: {body}"
            );
        }
    }

    /// Issue #2004 — the "resolve once, no chaining" contract, asserted
    /// rather than assumed.
    ///
    /// The rewrite pre-warm this epic wires up deliberately runs OUTSIDE
    /// every request (dev boot task + the `_redirects` watch task). The
    /// rejected alternative was to give this function a Cold-mode
    /// claim-and-render of its own, which would put dispatch machinery
    /// back on a rewrite's request path. This test is the guard against
    /// that being reintroduced — here or by a future refactor of
    /// `serve_from_waterfall`'s callers.
    ///
    /// Every one of the four legs a normal request can reach — plugin
    /// dev-middleware, embed handler, request-time SSR, render-on-request
    /// hook — is registered for the rewrite TARGET path and counts its
    /// own invocations. `GET /alias` must serve the page-cache bytes and
    /// leave all four counters at zero.
    ///
    /// **Each of the four zeroes is proven non-vacuous individually.**
    /// A single combined control (`GET /target` on the all-legs router)
    /// is not enough: the legs are a priority chain and the plugin leg
    /// wins it, so the embed / SSR / hook registrations would never be
    /// exercised at all and a mispatterned registration among them would
    /// leave three of the four zeroes meaningless while this docstring
    /// claimed otherwise. So the second half builds ONE router per leg,
    /// with only that leg registered, and proves a direct `GET /target`
    /// reaches it while `GET /alias` still does not.
    #[tokio::test]
    async fn rewrite_reruns_no_middleware_embed_ssr_or_render_hook() {
        use crate::embed_handlers::{erase_handler_for_test, EmbedHandler, EmbedHandlerSet};
        use crate::plugin_middleware::{
            DevMiddlewareDispatcher, DevMiddlewareSet, PluginDispatchError, PluginResponse,
        };
        use crate::render_hook::RenderOnRequestHook;
        use crate::ssr::{
            SsrDispatchError, SsrDispatcher, SsrRequest, SsrResponse, SsrRouteRecord, SsrRouteSet,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[derive(Default)]
        struct Counters {
            plugin: AtomicUsize,
            embed: AtomicUsize,
            ssr: AtomicUsize,
            hook: AtomicUsize,
        }

        struct CountingPlugin(Arc<Counters>);
        #[async_trait::async_trait]
        impl DevMiddlewareDispatcher for CountingPlugin {
            async fn dispatch(
                &self,
                _handler_id: &str,
                _request: PluginRequest,
            ) -> Result<PluginDispatchOutcome, PluginDispatchError> {
                self.0.plugin.fetch_add(1, Ordering::SeqCst);
                Ok(PluginDispatchOutcome::Response(PluginResponse {
                    status: 200,
                    headers: vec![("content-type".into(), "text/html".into())],
                    body: "<html><body>PLUGIN_LEG</body></html>".into(),
                    body_encoding: PluginResponseEncoding::Utf8,
                }))
            }
        }

        struct CountingSsr(Arc<Counters>);
        #[async_trait::async_trait]
        impl SsrDispatcher for CountingSsr {
            async fn dispatch(
                &self,
                _request: SsrRequest,
            ) -> Result<SsrResponse, SsrDispatchError> {
                self.0.ssr.fetch_add(1, Ordering::SeqCst);
                Ok(SsrResponse {
                    status: 200,
                    headers: vec![("content-type".into(), "text/html".into())],
                    body: b"<html><body>SSR_LEG</body></html>".to_vec(),
                })
            }
        }

        struct CountingHook(Arc<Counters>);
        #[async_trait::async_trait]
        impl RenderOnRequestHook for CountingHook {
            async fn render_if_stale(
                &self,
                _url_path: &str,
            ) -> Option<crate::render_hook::RenderFailure> {
                self.0.hook.fetch_add(1, Ordering::SeqCst);
                None
            }
        }

        /// Which dispatch legs a router registers for `/target`.
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Leg {
            Plugin,
            Embed,
            Ssr,
            Hook,
        }
        const ALL_LEGS: [Leg; 4] = [Leg::Plugin, Leg::Embed, Leg::Ssr, Leg::Hook];

        // Builds a router registering exactly `legs` for `/target`, plus
        // the `_redirects` rule and what a completed pre-warm leaves
        // behind: the target's bytes in the page cache, under the key the
        // enumerator emits.
        async fn router_for(counters: &Arc<Counters>, legs: &[Leg]) -> axum::Router {
            let mut state = test_state();
            state.redirects = Some(Arc::new(RwLock::new(Redirects::parse(
                "/alias /target 200\n",
            ))));
            if legs.contains(&Leg::Plugin) {
                state.plugins = Some(DevMiddlewareSet {
                    registrations: Arc::new(vec![PluginRegistration {
                        path: "/target".to_string(),
                        handler_id: "h".to_string(),
                        plugin: "counting".to_string(),
                    }]),
                    dispatcher: Arc::new(CountingPlugin(Arc::clone(counters))),
                });
            }
            if legs.contains(&Leg::Embed) {
                let embed_counters = Arc::clone(counters);
                state.embed_handlers = Some(EmbedHandlerSet::new(vec![EmbedHandler {
                    pattern: "/target".to_string(),
                    handler: erase_handler_for_test(move |_req, _params| {
                        let c = Arc::clone(&embed_counters);
                        async move {
                            c.embed.fetch_add(1, Ordering::SeqCst);
                            "<html><body>EMBED_LEG</body></html>"
                        }
                    }),
                }]));
            }
            if legs.contains(&Leg::Ssr) {
                state.ssr_routes = Some(Arc::new(RwLock::new(Some(SsrRouteSet::new(
                    vec![SsrRouteRecord {
                        pattern: "/target".to_string(),
                    }],
                    Arc::new(CountingSsr(Arc::clone(counters))),
                )))));
            }
            if legs.contains(&Leg::Hook) {
                let hook: Arc<dyn RenderOnRequestHook> =
                    Arc::new(CountingHook(Arc::clone(counters)));
                state.render_on_request_hook = Some(Arc::new(RwLock::new(Some(hook))));
            }
            state
                .pages
                .insert("/target", "<html><body>PREWARMED_TARGET</body></html>")
                .await;
            test_router(state)
        }

        fn snapshot(counters: &Counters) -> (usize, usize, usize, usize) {
            (
                counters.plugin.load(Ordering::SeqCst),
                counters.embed.load(Ordering::SeqCst),
                counters.ssr.load(Ordering::SeqCst),
                counters.hook.load(Ordering::SeqCst),
            )
        }

        async fn get(router: &axum::Router, uri: &str) -> (StatusCode, String) {
            let resp = router
                .clone()
                .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            let status = resp.status();
            (status, body_string(resp).await)
        }

        // 1. All four legs registered at once: `GET /alias` must reach
        //    none of them and serve the pre-warmed waterfall bytes.
        let counters = Arc::new(Counters::default());
        let router = router_for(&counters, &ALL_LEGS).await;
        let (status, body) = get(&router, "/alias").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body.contains("PREWARMED_TARGET"),
            "the rewrite must serve the pre-warmed waterfall bytes, got: {body}"
        );
        assert_eq!(
            snapshot(&counters),
            (0, 0, 0, 0),
            "a `_redirects` 200 rewrite must re-run no plugin dev-middleware, embed handler, \
             SSR dispatch, or render-on-request hook for its target",
        );

        // 2. Per-leg controls. The legs form a priority chain (plugin →
        //    redirects → embed → SSR → hook → waterfall), so on the
        //    all-legs router above only the plugin leg can ever win a
        //    direct request. Registering ONE leg at a time is what makes
        //    each of the four zeroes above load-bearing: every
        //    registration is shown to fire for a real `GET /target` on a
        //    router that is otherwise identical.
        for leg in ALL_LEGS {
            let (name, expected, marker) = match leg {
                Leg::Plugin => ("plugin", (1, 0, 0, 0), "PLUGIN_LEG"),
                Leg::Embed => ("embed", (0, 1, 0, 0), "EMBED_LEG"),
                Leg::Ssr => ("ssr", (0, 0, 1, 0), "SSR_LEG"),
                // The hook renders as a SIDE EFFECT and then falls
                // through, so its body is the waterfall's — the counter
                // is the only evidence it ran.
                Leg::Hook => ("hook", (0, 0, 0, 1), "PREWARMED_TARGET"),
            };
            let counters = Arc::new(Counters::default());
            let router = router_for(&counters, &[leg]).await;

            let (status, body) = get(&router, "/alias").await;
            assert_eq!(status, StatusCode::OK, "{name}: /alias");
            assert!(
                body.contains("PREWARMED_TARGET"),
                "{name}: /alias must still serve the pre-warmed bytes, got: {body}"
            );
            assert_eq!(
                snapshot(&counters),
                (0, 0, 0, 0),
                "{name}: the rewrite must not consult this leg even when it is the only one",
            );

            let (status, body) = get(&router, "/target").await;
            assert_eq!(status, StatusCode::OK, "{name}: /target");
            assert!(
                body.contains(marker),
                "{name}: a direct request must reach this leg, got: {body}"
            );
            assert_eq!(
                snapshot(&counters),
                expected,
                "{name}: the registration must be live, so its zero above means \
                 `not consulted for the rewrite`, never `never wired up`",
            );
        }
    }

    /// The base-prefixed counterpart of the test above: the emitted key must
    /// be the prefix-STRIPPED spelling the waterfall probes, even though the
    /// rule's target is authored in full-path spec form.
    #[tokio::test]
    async fn base_prefixed_prewarm_keys_are_what_the_live_rewrite_serves_from() {
        let parsed = Redirects::parse("/pj/site/alias /pj/site/rewritten/ 200\n");
        let plan = crate::rewrite_prewarm::prewarm_rewrite_targets(&parsed, Some("/pj/site"));
        assert_eq!(plan.targets.len(), 1);

        let mut state = test_state_with_base("/pj/site");
        state.redirects = Some(Arc::new(RwLock::new(parsed)));
        state
            .pages
            .insert(
                &plan.targets[0].lookup_keys[0],
                "<html><body>PREWARM_BASE_MARKER</body></html>",
            )
            .await;

        let resp = test_router_with_base(state)
            .oneshot(
                Request::builder()
                    .uri("/pj/site/alias")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_string(resp).await;
        assert!(
            body.contains("PREWARM_BASE_MARKER"),
            "base-prefixed rewrite must resolve from the pre-warm key: {body}"
        );
    }

    #[tokio::test]
    async fn base_prefix_redirects_match_full_path_and_rewrite_strips_base() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let public_root = tmp.path().to_path_buf();
        std::fs::write(
            public_root.join("_redirects"),
            b"this control file must never be served",
        )
        .unwrap();

        let mut state = test_state_with_base("/pj/site");
        state.public_root = public_root;
        state.redirects = Some(Arc::new(RwLock::new(Redirects::parse(
            "\
/pj/site/old /pj/site/new-page 302
/pj/site/rewrite-me /pj/site/rewritten/?literal=1 200
",
        ))));
        state
            .pages
            .insert(
                "/rewritten",
                "<html><body>BASE_REWRITE_TARGET_MARKER</body></html>",
            )
            .await;
        state
            .pages
            .insert(
                "/pass-through",
                "<html><body>BASE_PASS_THROUGH_MARKER</body></html>",
            )
            .await;
        let router = test_router_with_base(state);

        let redirect_resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/pj/site/old")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(redirect_resp.status(), StatusCode::FOUND);
        let location = redirect_resp
            .headers()
            .get(header::LOCATION)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default();
        assert_eq!(
            location, "/pj/site/new-page",
            "redirect Location must be the rule target exactly, not double-prefixed"
        );

        let rewrite_resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/pj/site/rewrite-me?request=ignored")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(rewrite_resp.status(), StatusCode::OK);
        let rewrite_body = body_string(rewrite_resp).await;
        assert!(
            rewrite_body.contains("BASE_REWRITE_TARGET_MARKER"),
            "base-prefixed 200 rewrite with literal query must resolve through the waterfall: {rewrite_body}"
        );

        let pass_through_resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/pj/site/pass-through")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(pass_through_resp.status(), StatusCode::OK);
        let pass_through_body = body_string(pass_through_resp).await;
        assert!(
            pass_through_body.contains("BASE_PASS_THROUGH_MARKER"),
            "non-matching full-path request must fall through to the ordinary dev waterfall: {pass_through_body}"
        );

        let prefixed_control_resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/pj/site/_redirects")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(prefixed_control_resp.status(), StatusCode::NOT_FOUND);
        let prefixed_control_body = body_string(prefixed_control_resp).await;
        assert!(
            !prefixed_control_body.contains("this control file must never be served"),
            "base-prefixed _redirects must remain hidden"
        );

        let bare_control_resp = router
            .oneshot(
                Request::builder()
                    .uri("/_redirects")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bare_control_resp.status(), StatusCode::NOT_FOUND);
        let bare_control_body = body_string(bare_control_resp).await;
        assert!(
            !bare_control_body.contains("this control file must never be served"),
            "bare _redirects must remain hidden even when a base is configured"
        );
    }

    #[tokio::test]
    async fn no_base_prefix_keeps_root_serving_directly() {
        // Regression guard: with `base_prefix: None` the router must
        // not introduce any redirect for `/` — that would break every
        // existing dev session.
        let state = test_state(); // base_prefix = None
        state
            .pages
            .insert("/", "<html><body>home</body></html>")
            .await;
        let router = test_router(state);

        let resp = router
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();

        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "GET / must serve directly when no base is set"
        );
    }

    // ---- dev-mode link rewrite (zfb#228 + zfb#229 follow-up) -----------
    //
    // Codex review of the merge caught that the dev server was serving
    // cached HTML verbatim, so user-authored `<a href="/about">` and
    // `<form action="/login">` literals weren't rewritten under a
    // `base` mount. Production builds rewrite on disk; the dev server
    // now mirrors that in-flight via `page_response_bytes`. These
    // tests pin both directions.

    #[tokio::test]
    async fn dev_rewrites_user_authored_a_href_under_base() {
        let state = test_state_with_base("/foo");
        state
            .pages
            .insert(
                "/",
                "<html><body><a href=\"/about\">About</a></body></html>",
            )
            .await;
        let router = test_router_with_base(state);

        let resp = router
            .oneshot(Request::builder().uri("/foo/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_string(resp).await;
        assert!(
            body.contains(r#"href="/foo/about""#),
            "user a-href should be rewritten under base; got: {body}"
        );
        // Bare unprefixed href must NOT survive — the whole point of
        // the fix is that clicking the rendered link lands inside the
        // configured base, not at the unprefixed root.
        assert!(
            !body.contains(r#"href="/about""#),
            "unprefixed href leaked into served HTML: {body}"
        );
    }

    #[tokio::test]
    async fn dev_rewrites_user_authored_form_action_under_base() {
        let state = test_state_with_base("/foo");
        state
            .pages
            .insert(
                "/",
                "<html><body><form action=\"/login\"><input/></form></body></html>",
            )
            .await;
        let router = test_router_with_base(state);

        let resp = router
            .oneshot(Request::builder().uri("/foo/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_string(resp).await;
        assert!(
            body.contains(r#"action="/foo/login""#),
            "form action should be rewritten under base; got: {body}"
        );
    }

    #[tokio::test]
    async fn dev_no_base_keeps_user_links_unchanged() {
        // Regression guard: existing projects without `base` set must
        // see byte-identical user links in the served HTML.
        let state = test_state();
        state
            .pages
            .insert(
                "/",
                "<html><body><a href=\"/about\">About</a></body></html>",
            )
            .await;
        let router = test_router(state);

        let resp = router
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let body = body_string(resp).await;
        assert!(
            body.contains(r#"href="/about""#),
            "no-base mode should not rewrite user href: {body}"
        );
    }

    #[tokio::test]
    async fn dev_rewrite_skips_data_no_base_opt_out() {
        let state = test_state_with_base("/foo");
        state
            .pages
            .insert(
                "/",
                "<html><body><a href=\"/legal\" data-no-base>legal</a></body></html>",
            )
            .await;
        let router = test_router_with_base(state);

        let resp = router
            .oneshot(Request::builder().uri("/foo/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let body = body_string(resp).await;
        assert!(
            body.contains(r#"href="/legal""#),
            "data-no-base opt-out should preserve original href: {body}"
        );
        assert!(
            !body.contains("/foo/legal"),
            "opt-out href should not be prefixed: {body}"
        );
    }

    /// A public file must remain reachable when the dev server runs
    /// under a `base` prefix. `GET /foo/logo.svg` with `base: "/foo"`
    /// resolves to `<public_root>/logo.svg` — the prefix is stripped
    /// before the on-disk fallback runs, matching the production
    /// `copy_public_dir` layout where `public/*` lands under the same
    /// `<base-segment>/` in `dist/`.
    #[tokio::test]
    async fn base_prefix_serves_public_file_at_prefixed_root() {
        // Stage a real public_root with a fixture file. The default
        // test_state_with_base uses a bogus path; override it here so
        // the on-disk read actually finds something.
        let tmp = tempfile::tempdir().expect("tempdir");
        let public_root = tmp.path().to_path_buf();
        std::fs::write(public_root.join("logo.svg"), b"<svg/>").unwrap();

        let mut state = test_state_with_base("/foo");
        state.public_root = public_root;
        let router = test_router_with_base(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/foo/logo.svg")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = to_bytes(resp.into_body(), 1_000_000).await.unwrap();
        assert_eq!(bytes.as_ref(), b"<svg/>");
    }

    /// Sibling check: under a `base` prefix, requesting the same file
    /// WITHOUT the prefix must 404 (lands in the outside-base 404
    /// handler), not silently serve the public file from the root.
    /// This locks in that the public on-disk fallback is gated by the
    /// prefix-stripping in `serve_page` and not reachable via a bare
    /// unprefixed URL.
    #[tokio::test]
    async fn base_prefix_unprefixed_public_path_is_not_served() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let public_root = tmp.path().to_path_buf();
        std::fs::write(public_root.join("logo.svg"), b"<svg/>").unwrap();

        let mut state = test_state_with_base("/foo");
        state.public_root = public_root;
        let router = test_router_with_base(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/logo.svg")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(
            resp.status(),
            StatusCode::NOT_FOUND,
            "bare unprefixed asset URL must not bypass the base prefix"
        );
    }

    // -------------------------------------------------------------------
    // Issue #899 — symlink-containment: symlinks pointing outside the
    // served root must be blocked; legitimate in-root symlinks must work.
    // -------------------------------------------------------------------

    /// A symlink inside `dist/` pointing OUTSIDE it must yield a 404,
    /// not silently serve the out-of-root target.
    #[cfg(unix)]
    #[tokio::test]
    async fn read_from_dist_rejects_out_of_root_symlink() {
        use std::os::unix::fs::symlink;

        let outside = tempfile::tempdir().expect("outside dir");
        std::fs::write(outside.path().join("secret.txt"), b"secret").unwrap();

        let dist = tempfile::tempdir().expect("dist dir");
        // Plant a symlink inside dist pointing at the outside file.
        symlink(
            outside.path().join("secret.txt"),
            dist.path().join("escape.txt"),
        )
        .unwrap();

        let result = read_from_dist(dist.path(), "escape.txt", None).await;
        assert!(
            result.is_none(),
            "out-of-root symlink in dist must not be served"
        );
    }

    /// A real file inside `dist/` is still served normally — the
    /// containment check must not break legitimate files.
    #[tokio::test]
    async fn read_from_dist_serves_real_in_root_file() {
        let dist = tempfile::tempdir().expect("dist dir");
        std::fs::write(dist.path().join("page.html"), b"<h1>hello</h1>").unwrap();

        let result = read_from_dist(dist.path(), "page.html", None).await;
        assert_eq!(result.as_deref(), Some(b"<h1>hello</h1>".as_ref()));
    }

    /// A symlink inside `dist/` that points to another file WITHIN `dist/`
    /// must still be served — in-root symlinks are legitimate.
    #[cfg(unix)]
    #[tokio::test]
    async fn read_from_dist_serves_in_root_symlink() {
        use std::os::unix::fs::symlink;

        let dist = tempfile::tempdir().expect("dist dir");
        std::fs::write(dist.path().join("real.html"), b"<h1>real</h1>").unwrap();
        // Symlink inside dist pointing at another file inside dist.
        symlink(
            dist.path().join("real.html"),
            dist.path().join("alias.html"),
        )
        .unwrap();

        let result = read_from_dist(dist.path(), "alias.html", None).await;
        assert_eq!(
            result.as_deref(),
            Some(b"<h1>real</h1>".as_ref()),
            "in-root symlink must be served"
        );
    }

    /// A symlink inside `public/` pointing OUTSIDE it must yield None.
    #[cfg(unix)]
    #[tokio::test]
    async fn read_from_public_rejects_out_of_root_symlink() {
        use std::os::unix::fs::symlink;

        let outside = tempfile::tempdir().expect("outside dir");
        std::fs::write(outside.path().join("secret.txt"), b"secret").unwrap();

        let public = tempfile::tempdir().expect("public dir");
        symlink(
            outside.path().join("secret.txt"),
            public.path().join("escape.txt"),
        )
        .unwrap();

        let result = read_from_public(public.path(), "escape.txt", None).await;
        assert!(
            result.is_none(),
            "out-of-root symlink in public must not be served"
        );
    }

    /// A real file inside `public/` is still served normally.
    #[tokio::test]
    async fn read_from_public_serves_real_in_root_file() {
        let public = tempfile::tempdir().expect("public dir");
        std::fs::write(public.path().join("logo.svg"), b"<svg/>").unwrap();

        let result = read_from_public(public.path(), "logo.svg", None).await;
        assert_eq!(result.as_deref(), Some(b"<svg/>".as_ref()));
    }

    /// A symlink inside `public/` that points to another file WITHIN
    /// `public/` must still be served.
    #[cfg(unix)]
    #[tokio::test]
    async fn read_from_public_serves_in_root_symlink() {
        use std::os::unix::fs::symlink;

        let public = tempfile::tempdir().expect("public dir");
        std::fs::write(public.path().join("real.svg"), b"<svg/>").unwrap();
        symlink(
            public.path().join("real.svg"),
            public.path().join("alias.svg"),
        )
        .unwrap();

        let result = read_from_public(public.path(), "alias.svg", None).await;
        assert_eq!(
            result.as_deref(),
            Some(b"<svg/>".as_ref()),
            "in-root symlink in public must be served"
        );
    }

    /// End-to-end router test: a symlink inside dist pointing outside
    /// the root must produce a 404 response via the dev server.
    #[cfg(unix)]
    #[tokio::test]
    async fn dev_server_rejects_out_of_root_symlink_in_dist() {
        use std::os::unix::fs::symlink;

        let outside = tempfile::tempdir().expect("outside dir");
        std::fs::write(outside.path().join("secret.txt"), b"secret").unwrap();

        let dist = tempfile::tempdir().expect("dist dir");
        symlink(
            outside.path().join("secret.txt"),
            dist.path().join("escape.txt"),
        )
        .unwrap();

        let (tx, _rx) = broadcast::channel::<ReloadEvent>(16);
        let state = AppState {
            mode: crate::ServerMode::Dev,
            pages: PageCache::new(),
            broadcast: tx,
            dev_errors: Default::default(),
            plugins: None,
            injected_routes: None,
            ssr_routes: None,
            embed_handlers: None,
            dist_root: dist.path().to_path_buf(),
            html_root: dist.path().to_path_buf(),
            public_root: std::env::temp_dir().join("zfb-test-public"),
            base_prefix: None,
            trailing_slash: false,
            islands_bundle_url: None,
            css_bundle_url: None,
            host_validation: crate::host_validation::HostValidation::disabled(),
            render_on_request_hook: None,
            dev_route_diagnostics: None,
            redirects: None,
            canonical_html_root: None,
            canonical_dist_root: None,
            dev_assets_root: None,
            dev_dist_seed: true,
            canonical_public_root: None,
        };
        let router = build_router(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/escape.txt")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_ne!(
            resp.status(),
            StatusCode::OK,
            "out-of-root symlink in dist must not be served (got {:?})",
            resp.status()
        );
    }

    /// #5311: in dev, a link under `public/` is followed when its real
    /// target stays inside the project (as `zfb build` copies it) and never
    /// when it leaves the project, points into a folder zfb writes, or
    /// reaches outside through a second link. Preview keeps `public/` alone.
    #[cfg(unix)]
    #[tokio::test]
    async fn dev_follows_public_links_only_inside_the_project() {
        use std::os::unix::fs::symlink;

        let outside = tempfile::tempdir().expect("outside dir");
        let outside = outside.path().canonicalize().unwrap();
        std::fs::write(outside.join("secret.txt"), b"SECRET").unwrap();
        let tmp = tempfile::tempdir().expect("project dir");
        let project = tmp.path().canonicalize().unwrap().join("site");
        let public = project.join("public");
        let shared = project.join("shared");
        std::fs::create_dir_all(public.join("sub")).unwrap();
        std::fs::create_dir_all(shared.join("deep")).unwrap();
        std::fs::create_dir_all(project.join("dist")).unwrap();
        std::fs::write(project.join("zfb.config.json"), "{}").unwrap();
        std::fs::write(shared.join("hello.txt"), b"HELLO").unwrap();
        std::fs::write(shared.join("deep/nested.txt"), b"NESTED").unwrap();
        std::fs::write(project.join("dist/built.txt"), b"BUILT").unwrap();
        symlink(outside.join("secret.txt"), shared.join("escape.txt")).unwrap();
        symlink("hello.txt", shared.join("alias.txt")).unwrap();
        // A folder link, a file link, a link to a link, a link whose target
        // climbs out with `..`, an absolute link out, and a link into dist.
        symlink("../shared", public.join("shared")).unwrap();
        symlink("../../shared/hello.txt", public.join("sub/hello.txt")).unwrap();
        symlink("../shared/alias.txt", public.join("alias.txt")).unwrap();
        symlink("../shared/escape.txt", public.join("chained.txt")).unwrap();
        let up = std::iter::repeat_n("..", project.components().count())
            .collect::<Vec<_>>()
            .join("/");
        symlink(
            format!("../{up}{}/secret.txt", outside.display()),
            public.join("climb.txt"),
        )
        .unwrap();
        symlink(outside.join("secret.txt"), public.join("absolute.txt")).unwrap();
        symlink("../dist/built.txt", public.join("built.txt")).unwrap();
        zfb_types::links::register_generated_dirs([project.join("dist")]);

        let state = |mode| {
            let (tx, _rx) = broadcast::channel::<ReloadEvent>(16);
            AppState {
                mode,
                pages: PageCache::new(),
                broadcast: tx,
                dev_errors: Default::default(),
                plugins: None,
                injected_routes: None,
                ssr_routes: None,
                embed_handlers: None,
                dist_root: tmp.path().join("no-dist"),
                html_root: tmp.path().join("no-html"),
                public_root: public.clone(),
                base_prefix: None,
                trailing_slash: false,
                islands_bundle_url: None,
                css_bundle_url: None,
                host_validation: crate::host_validation::HostValidation::disabled(),
                render_on_request_hook: None,
                dev_route_diagnostics: None,
                redirects: None,
                canonical_html_root: None,
                canonical_dist_root: None,
                dev_assets_root: None,
                dev_dist_seed: false,
                canonical_public_root: std::fs::canonicalize(&public).ok(),
            }
        };
        async fn get(state: AppState, uri: &str) -> (StatusCode, String) {
            let resp = build_router(state)
                .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            let status = resp.status();
            let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            (status, String::from_utf8_lossy(&body).into_owned())
        }

        for (uri, marker) in [
            ("/shared/hello.txt", "HELLO"),
            ("/shared/deep/nested.txt", "NESTED"),
            ("/sub/hello.txt", "HELLO"),
            ("/alias.txt", "HELLO"),
        ] {
            let (status, body) = get(state(crate::ServerMode::Dev), uri).await;
            assert_eq!(status, StatusCode::OK, "{uri}");
            assert!(body.contains(marker), "{uri}: {body}");
        }
        for uri in [
            "/shared/escape.txt",
            "/chained.txt",
            "/climb.txt",
            "/absolute.txt",
            "/built.txt",
            "/%2e%2e/shared/hello.txt",
            "/shared/%2e%2e/%2e%2e/secret.txt",
        ] {
            let (status, body) = get(state(crate::ServerMode::Dev), uri).await;
            assert_ne!(status, StatusCode::OK, "{uri}");
            assert!(!body.contains("SECRET") && !body.contains("BUILT"), "{uri}");
        }
        let (status, _) = get(state(crate::ServerMode::Preview), "/shared/hello.txt").await;
        assert_ne!(
            status,
            StatusCode::OK,
            "preview serves public/ targets only"
        );
    }

    /// End-to-end router test: a symlink inside public pointing outside
    /// the root must produce a 404 response via the dev server.
    #[cfg(unix)]
    #[tokio::test]
    async fn dev_server_rejects_out_of_root_symlink_in_public() {
        use std::os::unix::fs::symlink;

        let outside = tempfile::tempdir().expect("outside dir");
        std::fs::write(outside.path().join("secret.txt"), b"secret").unwrap();

        let public = tempfile::tempdir().expect("public dir");
        symlink(
            outside.path().join("secret.txt"),
            public.path().join("escape.txt"),
        )
        .unwrap();

        let (tx, _rx) = broadcast::channel::<ReloadEvent>(16);
        let dist = tempfile::tempdir().expect("dist dir");
        let state = AppState {
            mode: crate::ServerMode::Dev,
            pages: PageCache::new(),
            broadcast: tx,
            dev_errors: Default::default(),
            plugins: None,
            injected_routes: None,
            ssr_routes: None,
            embed_handlers: None,
            dist_root: dist.path().to_path_buf(),
            html_root: dist.path().to_path_buf(),
            public_root: public.path().to_path_buf(),
            base_prefix: None,
            trailing_slash: false,
            islands_bundle_url: None,
            css_bundle_url: None,
            host_validation: crate::host_validation::HostValidation::disabled(),
            render_on_request_hook: None,
            dev_route_diagnostics: None,
            redirects: None,
            canonical_html_root: None,
            canonical_dist_root: None,
            dev_assets_root: None,
            dev_dist_seed: true,
            canonical_public_root: None,
        };
        let router = build_router(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/escape.txt")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_ne!(
            resp.status(),
            StatusCode::OK,
            "out-of-root symlink in public must not be served (got {:?})",
            resp.status()
        );
    }

    /// End-to-end router test: a symlink inside `dist/assets/` pointing
    /// outside the dist root must produce a 404 for the `/assets/` route.
    #[cfg(unix)]
    #[tokio::test]
    async fn dev_server_rejects_out_of_root_symlink_in_assets() {
        use std::os::unix::fs::symlink;

        let outside = tempfile::tempdir().expect("outside dir");
        std::fs::write(outside.path().join("secret.txt"), b"secret").unwrap();

        let dist = tempfile::tempdir().expect("dist dir");
        let assets_dir = dist.path().join("assets");
        std::fs::create_dir_all(&assets_dir).expect("mk assets dir");
        // Symlink inside assets pointing to a file outside dist.
        symlink(
            outside.path().join("secret.txt"),
            assets_dir.join("evil.txt"),
        )
        .unwrap();

        let (tx, _rx) = broadcast::channel::<ReloadEvent>(16);
        let state = AppState {
            mode: crate::ServerMode::Dev,
            pages: PageCache::new(),
            broadcast: tx,
            dev_errors: Default::default(),
            plugins: None,
            injected_routes: None,
            ssr_routes: None,
            embed_handlers: None,
            dist_root: dist.path().to_path_buf(),
            html_root: dist.path().to_path_buf(),
            public_root: std::env::temp_dir().join("zfb-test-public"),
            base_prefix: None,
            trailing_slash: false,
            islands_bundle_url: None,
            css_bundle_url: None,
            host_validation: crate::host_validation::HostValidation::disabled(),
            render_on_request_hook: None,
            dev_route_diagnostics: None,
            redirects: None,
            canonical_html_root: None,
            canonical_dist_root: None,
            dev_assets_root: None,
            dev_dist_seed: true,
            canonical_public_root: None,
        };
        let router = build_router(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/assets/evil.txt")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(
            resp.status(),
            StatusCode::NOT_FOUND,
            "out-of-root symlink in dist/assets must not be served (got {:?})",
            resp.status()
        );
    }

    /// End-to-end router test: a symlink inside `dist/assets/` pointing
    /// to another file **inside** `dist/assets/` must still be served.
    #[cfg(unix)]
    #[tokio::test]
    async fn dev_server_serves_in_root_symlink_in_assets() {
        use std::os::unix::fs::symlink;

        let dist = tempfile::tempdir().expect("dist dir");
        let assets_dir = dist.path().join("assets");
        std::fs::create_dir_all(&assets_dir).expect("mk assets dir");
        std::fs::write(assets_dir.join("real.css"), b"body{}").unwrap();
        // Symlink inside assets pointing to another file inside assets.
        symlink(assets_dir.join("real.css"), assets_dir.join("alias.css")).unwrap();

        let (tx, _rx) = broadcast::channel::<ReloadEvent>(16);
        let state = AppState {
            mode: crate::ServerMode::Dev,
            pages: PageCache::new(),
            broadcast: tx,
            dev_errors: Default::default(),
            plugins: None,
            injected_routes: None,
            ssr_routes: None,
            embed_handlers: None,
            dist_root: dist.path().to_path_buf(),
            html_root: dist.path().to_path_buf(),
            public_root: std::env::temp_dir().join("zfb-test-public"),
            base_prefix: None,
            trailing_slash: false,
            islands_bundle_url: None,
            css_bundle_url: None,
            host_validation: crate::host_validation::HostValidation::disabled(),
            render_on_request_hook: None,
            dev_route_diagnostics: None,
            redirects: None,
            canonical_html_root: None,
            canonical_dist_root: None,
            dev_assets_root: None,
            dev_dist_seed: true,
            canonical_public_root: None,
        };
        let router = build_router(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/assets/alias.css")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "in-root symlink in dist/assets must be served (got {:?})",
            resp.status()
        );
    }

    /// End-to-end router test: a normal (non-symlink) asset in `dist/assets/`
    /// must be served with the correct content type.
    #[tokio::test]
    async fn dev_server_serves_normal_asset_with_correct_content_type() {
        let dist = tempfile::tempdir().expect("dist dir");
        let assets_dir = dist.path().join("assets");
        std::fs::create_dir_all(&assets_dir).expect("mk assets dir");
        std::fs::write(assets_dir.join("main.js"), b"console.log(1)").unwrap();

        let (tx, _rx) = broadcast::channel::<ReloadEvent>(16);
        let state = AppState {
            mode: crate::ServerMode::Dev,
            pages: PageCache::new(),
            broadcast: tx,
            dev_errors: Default::default(),
            plugins: None,
            injected_routes: None,
            ssr_routes: None,
            embed_handlers: None,
            dist_root: dist.path().to_path_buf(),
            html_root: dist.path().to_path_buf(),
            public_root: std::env::temp_dir().join("zfb-test-public"),
            base_prefix: None,
            trailing_slash: false,
            islands_bundle_url: None,
            css_bundle_url: None,
            host_validation: crate::host_validation::HostValidation::disabled(),
            render_on_request_hook: None,
            dev_route_diagnostics: None,
            redirects: None,
            canonical_html_root: None,
            canonical_dist_root: None,
            dev_assets_root: None,
            dev_dist_seed: true,
            canonical_public_root: None,
        };
        let router = build_router(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/assets/main.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(resp.status(), StatusCode::OK);
        let ct = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            ct.contains("javascript") || ct.contains("application/js"),
            "normal asset in dist/assets must have JS content-type, got: {ct}"
        );
    }

    /// End-to-end router test: a HEAD request to an asset in `dist/assets/`
    /// must be served (200) with an empty body.
    #[tokio::test]
    async fn dev_server_head_request_for_asset_is_ok() {
        let dist = tempfile::tempdir().expect("dist dir");
        let assets_dir = dist.path().join("assets");
        std::fs::create_dir_all(&assets_dir).expect("mk assets dir");
        std::fs::write(assets_dir.join("style.css"), b"body{}").unwrap();

        let (tx, _rx) = broadcast::channel::<ReloadEvent>(16);
        let state = AppState {
            mode: crate::ServerMode::Dev,
            pages: PageCache::new(),
            broadcast: tx,
            dev_errors: Default::default(),
            plugins: None,
            injected_routes: None,
            ssr_routes: None,
            embed_handlers: None,
            dist_root: dist.path().to_path_buf(),
            html_root: dist.path().to_path_buf(),
            public_root: std::env::temp_dir().join("zfb-test-public"),
            base_prefix: None,
            trailing_slash: false,
            islands_bundle_url: None,
            css_bundle_url: None,
            host_validation: crate::host_validation::HostValidation::disabled(),
            render_on_request_hook: None,
            dev_route_diagnostics: None,
            redirects: None,
            canonical_html_root: None,
            canonical_dist_root: None,
            dev_assets_root: None,
            dev_dist_seed: true,
            canonical_public_root: None,
        };
        let router = build_router(state);

        let resp = router
            .oneshot(
                Request::builder()
                    .method("HEAD")
                    .uri("/assets/style.css")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "HEAD request for existing asset must return 200"
        );
        let body_bytes = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
        assert!(
            body_bytes.is_empty(),
            "HEAD response body must be empty (got {} bytes)",
            body_bytes.len()
        );
    }

    // --- LAN security: origin_rejection unit tests -----------------------
    //
    // These tests call `origin_rejection` directly to cover the
    // fail-closed missing-Origin path and the loopback short-circuit
    // without needing a full plugin/SSR stack wired up.

    fn enforced_state_for_mode(mode: crate::ServerMode) -> AppState {
        let (tx, _rx) = broadcast::channel::<ReloadEvent>(16);
        let dist = std::env::temp_dir().join("zfb-test-dist");
        AppState {
            mode,
            pages: PageCache::new(),
            broadcast: tx,
            dev_errors: Default::default(),
            plugins: None,
            injected_routes: None,
            ssr_routes: None,
            embed_handlers: None,
            dist_root: dist.clone(),
            html_root: dist,
            public_root: std::env::temp_dir().join("zfb-test-public"),
            base_prefix: None,
            trailing_slash: false,
            islands_bundle_url: None,
            css_bundle_url: None,
            // Non-loopback bind → enforcement on.
            host_validation: crate::host_validation::HostValidation::for_bind(
                std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED),
                None,
                &[],
                mode,
            ),
            render_on_request_hook: None,
            dev_route_diagnostics: None,
            redirects: None,
            canonical_html_root: None,
            canonical_dist_root: None,
            dev_assets_root: None,
            dev_dist_seed: true,
            canonical_public_root: None,
        }
    }

    fn enforced_state() -> AppState {
        enforced_state_for_mode(crate::ServerMode::Dev)
    }

    fn with_test_embed_handler(mut state: AppState) -> AppState {
        state.embed_handlers = Some(crate::embed_handlers::EmbedHandlerSet::new(vec![
            crate::embed_handlers::EmbedHandler {
                pattern: "/secure".to_string(),
                handler: crate::embed_handlers::erase_handler_for_test(|_req, _params| async {
                    axum::response::Html("<html><body>secure</body></html>")
                }),
            },
        ]));
        state
    }

    #[tokio::test]
    async fn host_rejection_html_publishes_dev_headers_but_not_preview_headers() {
        let mut dev_state = enforced_state();
        dev_state.islands_bundle_url = Some(Arc::new(RwLock::new(
            crate::DevPublicationState::from_islands_url(None),
        )));
        let dev_response = build_router(dev_state)
            .oneshot(
                Request::builder()
                    .uri("/")
                    .header(header::HOST, "evil.test:3000")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(dev_response.status(), StatusCode::FORBIDDEN);
        assert_dev_publication_headers(&dev_response, "0", "true");

        let preview_response = build_router(enforced_state_for_mode(crate::ServerMode::Preview))
            .oneshot(
                Request::builder()
                    .uri("/")
                    .header(header::HOST, "evil.test:3000")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(preview_response.status(), StatusCode::FORBIDDEN);
        assert!(preview_response
            .headers()
            .get("x-zfb-dev-generation")
            .is_none());
        assert!(preview_response.headers().get("x-zfb-dev-ready").is_none());
    }

    #[tokio::test]
    async fn origin_rejection_html_publishes_dev_headers_but_not_preview_headers() {
        let dev_response = build_router(with_test_embed_handler(enforced_state()))
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/secure")
                    .header(header::HOST, "localhost:3000")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(dev_response.status(), StatusCode::FORBIDDEN);
        assert_dev_publication_headers(&dev_response, "0", "false");

        let preview_state =
            with_test_embed_handler(enforced_state_for_mode(crate::ServerMode::Preview));
        let preview_response = build_router(preview_state)
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/secure")
                    .header(header::HOST, "localhost:3000")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(preview_response.status(), StatusCode::FORBIDDEN);
        assert!(preview_response
            .headers()
            .get("x-zfb-dev-generation")
            .is_none());
        assert!(preview_response.headers().get("x-zfb-dev-ready").is_none());
    }

    #[test]
    fn origin_rejection_get_is_always_allowed() {
        let state = enforced_state();
        let headers = HeaderMap::new();
        // GET with no Origin must pass even when enforced.
        let result = origin_rejection(&state, &Method::GET, &headers);
        assert!(
            result.is_none(),
            "GET without Origin must not be rejected when enforced"
        );
        // HEAD likewise.
        let result = origin_rejection(&state, &Method::HEAD, &headers);
        assert!(
            result.is_none(),
            "HEAD without Origin must not be rejected when enforced"
        );
    }

    #[test]
    fn origin_rejection_missing_origin_rejected_when_enforced() {
        let state = enforced_state();
        let headers = HeaderMap::new(); // no Origin
        let result = origin_rejection(&state, &Method::POST, &headers);
        assert!(
            result.is_some(),
            "POST without Origin must be 403 when enforced"
        );
        let resp = result.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "missing Origin on enforced server must be 403"
        );
    }

    #[test]
    fn origin_rejection_missing_origin_allowed_on_loopback() {
        let state = test_state(); // host_validation: disabled (loopback)
        let headers = HeaderMap::new();
        // Not enforced — missing Origin must not reject.
        let result = origin_rejection(&state, &Method::POST, &headers);
        assert!(
            result.is_none(),
            "POST without Origin must be allowed on loopback-bound server"
        );
    }

    #[test]
    fn origin_rejection_present_allowed_origin_passes() {
        let state = enforced_state();
        let mut headers = HeaderMap::new();
        // localhost is always in the built-in allowlist.
        headers.insert(header::ORIGIN, "http://localhost:3000".parse().unwrap());
        let result = origin_rejection(&state, &Method::POST, &headers);
        assert!(
            result.is_none(),
            "POST from localhost Origin must pass when enforced"
        );
    }

    #[test]
    fn origin_rejection_disallowed_origin_rejected_when_enforced() {
        let state = enforced_state();
        let mut headers = HeaderMap::new();
        headers.insert(header::ORIGIN, "https://evil.test".parse().unwrap());
        let result = origin_rejection(&state, &Method::POST, &headers);
        assert!(
            result.is_some(),
            "POST from disallowed Origin must be 403 when enforced"
        );
        assert_eq!(result.unwrap().status(), StatusCode::FORBIDDEN);
    }

    // --- LAN security: DefaultBodyLimit (body size cap) ---------------

    #[tokio::test]
    async fn router_rejects_oversized_post_body() {
        let state = test_state();
        let router = test_router(state);

        // 2 MiB + 1 byte — just over the cap set in build_router.
        let oversized = vec![b'x'; 2 * 1024 * 1024 + 1];
        let resp = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/")
                    .header(header::CONTENT_TYPE, "application/octet-stream")
                    .header(header::CONTENT_LENGTH, oversized.len().to_string())
                    .body(Body::from(oversized))
                    .unwrap(),
            )
            .await
            .unwrap();

        // axum returns 413 Payload Too Large when DefaultBodyLimit is exceeded.
        assert_eq!(
            resp.status(),
            StatusCode::PAYLOAD_TOO_LARGE,
            "POST body exceeding 2 MiB cap must be rejected with 413"
        );
    }

    mod dev_404_diagnosis {
        use super::*;
        use crate::dev_404_diagnostics::{DevRouteDiagnosis, DevRouteDiagnostics};
        use std::collections::HashSet;
        use std::sync::Mutex;

        #[derive(Default)]
        struct FakeRoutes {
            known: RwLock<HashSet<String>>,
            refreshing: std::sync::atomic::AtomicBool,
            unavailable: std::sync::atomic::AtomicBool,
            seen: Mutex<Vec<String>>,
        }

        impl FakeRoutes {
            fn with(urls: &[&str]) -> Arc<Self> {
                let fake = Self::default();
                fake.known
                    .write()
                    .unwrap()
                    .extend(urls.iter().map(|u| (*u).to_string()));
                Arc::new(fake)
            }

            fn seen(&self) -> Vec<String> {
                self.seen.lock().unwrap().clone()
            }
        }

        impl DevRouteDiagnostics for FakeRoutes {
            fn diagnose(&self, url_path: &str) -> DevRouteDiagnosis {
                use std::sync::atomic::Ordering;
                self.seen.lock().unwrap().push(url_path.to_string());
                if self.unavailable.load(Ordering::SeqCst) {
                    return DevRouteDiagnosis::Unavailable;
                }
                if self.known.read().unwrap().contains(url_path) {
                    DevRouteDiagnosis::RouteKnownNotRendered {
                        activity: if self.refreshing.load(Ordering::SeqCst) {
                            crate::RenderActivity::RefreshInProgress
                        } else {
                            crate::RenderActivity::Idle
                        },
                    }
                } else {
                    DevRouteDiagnosis::NotInRouteTable
                }
            }
        }

        fn router_with(mut state: AppState, fake: &Arc<FakeRoutes>) -> Router {
            state.dev_route_diagnostics = Some(fake.clone() as crate::DevRouteDiagnosticsHandle);
            build_router(state)
        }

        async fn request(router: &Router, method: &str, uri: &str) -> Response {
            router
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(uri)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
        }

        fn reason(resp: &Response) -> Option<String> {
            resp.headers()
                .get("x-zfb-dev-404-reason")
                .map(|v| v.to_str().unwrap().to_string())
        }

        #[tokio::test]
        async fn known_and_absent_routes_report_distinct_reasons() {
            let fake = FakeRoutes::with(&["/blog/known"]);
            let router = router_with(test_state(), &fake);

            let known = request(&router, "GET", "/blog/known").await;
            assert_eq!(known.status(), StatusCode::NOT_FOUND);
            assert_eq!(reason(&known).as_deref(), Some("route-known-not-rendered"));
            assert_eq!(
                known.headers().get(header::CACHE_CONTROL).unwrap(),
                "no-store"
            );
            let body = body_string(known).await;
            assert!(body.contains("404 — page not in cache"), "{body}");
            assert!(body.contains("The dev server has no rendered HTML for this URL."));
            assert!(body.contains("is in the dev server's current route table"));
            assert!(!body.contains("refresh is in progress"), "{body}");
            assert!(body.contains(LIVERELOAD_TAG), "{body}");

            let gone = request(&router, "GET", "/blog/gone").await;
            assert_eq!(gone.status(), StatusCode::NOT_FOUND);
            assert_eq!(reason(&gone).as_deref(), Some("not-in-route-table"));
            let body = body_string(gone).await;
            assert!(body.contains("page not in cache"), "{body}");
            assert!(body.contains("is not in the dev server's current route table"));
            assert!(body.contains(LIVERELOAD_TAG), "{body}");
        }

        #[tokio::test]
        async fn diagnosis_follows_live_route_table_updates() {
            let fake = FakeRoutes::with(&["/a"]);
            let router = router_with(test_state(), &fake);
            assert_eq!(
                reason(&request(&router, "GET", "/a").await).as_deref(),
                Some("route-known-not-rendered")
            );
            fake.known.write().unwrap().remove("/a");
            assert_eq!(
                reason(&request(&router, "GET", "/a").await).as_deref(),
                Some("not-in-route-table")
            );
            fake.known.write().unwrap().insert("/a".to_string());
            fake.refreshing
                .store(true, std::sync::atomic::Ordering::SeqCst);
            let resp = request(&router, "GET", "/a").await;
            assert_eq!(reason(&resp).as_deref(), Some("route-known-not-rendered"));
            assert!(body_string(resp).await.contains("refresh is in progress"));
        }

        #[tokio::test]
        async fn unavailable_provider_reports_neutral_reason() {
            let fake = FakeRoutes::with(&["/a"]);
            fake.unavailable
                .store(true, std::sync::atomic::Ordering::SeqCst);
            let router = router_with(test_state(), &fake);
            let resp = request(&router, "GET", "/a").await;
            assert_eq!(resp.status(), StatusCode::NOT_FOUND);
            assert_eq!(reason(&resp).as_deref(), Some("unavailable"));
            let body = body_string(resp).await;
            assert!(body.contains("cannot yet tell"), "{body}");
            assert!(!body.contains("route table:"), "{body}");
        }

        #[tokio::test]
        async fn head_carries_reason_header() {
            let fake = FakeRoutes::with(&["/a"]);
            let router = router_with(test_state(), &fake);
            let known = request(&router, "HEAD", "/a").await;
            assert_eq!(known.status(), StatusCode::NOT_FOUND);
            assert_eq!(reason(&known).as_deref(), Some("route-known-not-rendered"));
            let gone = request(&router, "HEAD", "/b").await;
            assert_eq!(gone.status(), StatusCode::NOT_FOUND);
            assert_eq!(reason(&gone).as_deref(), Some("not-in-route-table"));
        }

        #[tokio::test]
        async fn provider_sees_base_stripped_canonical_url() {
            let fake = FakeRoutes::with(&["/posts/caf%C3%A9"]);
            let router = router_with(test_state_with_base("/foo"), &fake);
            let resp = request(&router, "GET", "/foo/posts/caf%C3%A9?x=1").await;
            assert_eq!(reason(&resp).as_deref(), Some("route-known-not-rendered"));
            let resp = request(&router, "GET", "/foo/").await;
            assert_eq!(reason(&resp).as_deref(), Some("not-in-route-table"));
            assert_eq!(fake.seen(), vec!["/posts/caf%C3%A9", "/"]);
        }

        #[tokio::test]
        async fn successful_and_non_waterfall_responses_carry_no_reason() {
            let fake = FakeRoutes::with(&["/cached"]);
            let state = test_state();
            state
                .pages
                .insert("/cached", "<html><body>ok</body></html>")
                .await;
            let router = router_with(state, &fake);
            let ok = request(&router, "GET", "/cached").await;
            assert_eq!(ok.status(), StatusCode::OK);
            assert!(reason(&ok).is_none());
            let head = request(&router, "HEAD", "/cached").await;
            assert_eq!(head.status(), StatusCode::OK);
            assert!(reason(&head).is_none());
            let post = request(&router, "POST", "/cached").await;
            assert_eq!(post.status(), StatusCode::METHOD_NOT_ALLOWED);
            assert!(reason(&post).is_none());
            let script = request(&router, "GET", "/__zfb/livereload.js").await;
            assert!(reason(&script).is_none());
            assert!(fake.seen().is_empty(), "{:?}", fake.seen());
        }

        #[tokio::test]
        async fn without_provider_or_outside_dev_the_404_is_unchanged() {
            let resp = request(&build_router(test_state()), "GET", "/missing").await;
            assert!(reason(&resp).is_none());
            let body = body_string(resp).await;
            assert!(!body.contains("data-zfb-dev-404-reason"), "{body}");

            let fake = FakeRoutes::with(&[]);
            let mut preview = test_state();
            preview.mode = crate::ServerMode::Preview;
            let resp = request(&router_with(preview, &fake), "GET", "/missing").await;
            assert_eq!(resp.status(), StatusCode::NOT_FOUND);
            assert!(reason(&resp).is_none());
            assert_eq!(body_string(resp).await, DEV_404_BODY);
            assert!(fake.seen().is_empty());
        }

        #[tokio::test]
        async fn dynamic_injected_pattern_is_never_reported_absent() {
            let fake = FakeRoutes::with(&["/preset-about"]);
            let mut state = test_state();
            state.injected_routes = Some(crate::injected_routes::InjectedRouteSet::new(vec![
                zfb_build::InjectedRoute {
                    pattern: "/preset-docs/[slug]".into(),
                    entrypoint: PathBuf::from("/tmp/preset-docs.tsx"),
                    plugin: "preset".into(),
                    prerender: None,
                },
            ]));
            let router = router_with(state, &fake);

            let claimed = request(&router, "GET", "/preset-docs/intro").await;
            assert_eq!(claimed.status(), StatusCode::NOT_FOUND);
            assert_eq!(reason(&claimed).as_deref(), Some("unavailable"));
            let body = body_string(claimed).await;
            assert!(!body.contains("removed or renamed"), "{body}");

            let known = request(&router, "GET", "/preset-about").await;
            assert_eq!(reason(&known).as_deref(), Some("route-known-not-rendered"));
            let unclaimed = request(&router, "GET", "/elsewhere/intro").await;
            assert_eq!(reason(&unclaimed).as_deref(), Some("not-in-route-table"));
        }

        #[tokio::test]
        async fn rewrite_target_miss_carries_no_diagnosis() {
            let fake = FakeRoutes::with(&["/target"]);
            let mut state = test_state();
            state.redirects = Some(Arc::new(RwLock::new(Redirects::parse(
                "/alias /target 200\n",
            ))));
            let router = router_with(state, &fake);

            let resp = request(&router, "GET", "/alias").await;
            assert_eq!(resp.status(), StatusCode::NOT_FOUND);
            assert!(reason(&resp).is_none());
            let body = body_string(resp).await;
            assert!(body.contains("page not in cache"), "{body}");
            assert!(!body.contains("data-zfb-dev-404-reason"), "{body}");
            assert!(fake.seen().is_empty(), "{:?}", fake.seen());

            let direct = request(&router, "GET", "/target").await;
            assert_eq!(reason(&direct).as_deref(), Some("route-known-not-rendered"));
        }

        // cli-3 (#5341): a missing page answers with the project's own
        // `pages/404.tsx`, as `zfb preview` does, not dev's internal view.
        const PROJECT_404: &str = "<html><body>PROJECT_NOT_FOUND</body></html>";

        struct Project404Hook {
            fail_404: bool,
            calls: Mutex<Vec<String>>,
        }

        #[async_trait::async_trait]
        impl crate::render_hook::RenderOnRequestHook for Project404Hook {
            async fn render_if_stale(
                &self,
                url_path: &str,
            ) -> Option<crate::render_hook::RenderFailure> {
                self.calls.lock().unwrap().push(url_path.to_string());
                (self.fail_404 && url_path == "/404").then(|| crate::render_hook::RenderFailure {
                    message: "pages/404.tsx: boom".to_string(),
                })
            }
        }

        async fn navigate(router: &Router, uri: &str, accept: &str) -> Response {
            router
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(uri)
                        .header(header::ACCEPT, accept)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
        }

        const BROWSER_ACCEPT: &str = "text/html,application/xhtml+xml,*/*;q=0.8";

        async fn project_with_404(hook: Option<Arc<Project404Hook>>) -> Router {
            let fake = FakeRoutes::with(&["/404"]);
            let mut state = test_state();
            state.pages.insert("/404", PROJECT_404).await;
            if let Some(hook) = hook {
                let hook: Arc<dyn crate::render_hook::RenderOnRequestHook> = hook;
                state.render_on_request_hook = Some(Arc::new(RwLock::new(Some(hook))));
            }
            router_with(state, &fake)
        }

        #[tokio::test]
        async fn missing_page_navigation_serves_the_project_404_page() {
            let hook = Arc::new(Project404Hook {
                fail_404: false,
                calls: Mutex::new(Vec::new()),
            });
            let router = project_with_404(Some(hook.clone())).await;
            let resp = navigate(&router, "/nope", BROWSER_ACCEPT).await;
            assert_eq!(resp.status(), StatusCode::NOT_FOUND);
            assert_eq!(reason(&resp).as_deref(), Some("not-in-route-table"));
            let body = body_string(resp).await;
            assert!(body.contains("PROJECT_NOT_FOUND"), "{body}");
            assert!(body.contains("livereload"), "{body}");
            assert!(!body.contains("page not in cache"), "{body}");
            assert_eq!(*hook.calls.lock().unwrap(), vec!["/nope", "/404"]);
        }

        #[tokio::test]
        async fn asset_misses_keep_the_dev_404_and_render_nothing() {
            let hook = Arc::new(Project404Hook {
                fail_404: false,
                calls: Mutex::new(Vec::new()),
            });
            let router = project_with_404(Some(hook.clone())).await;
            for accept in ["image/avif,image/webp,*/*", "*/*"] {
                let resp = navigate(&router, "/missing.png", accept).await;
                assert_eq!(resp.status(), StatusCode::NOT_FOUND);
                let body = body_string(resp).await;
                assert!(body.contains("page not in cache"), "{accept}: {body}");
            }
            assert!(
                !hook.calls.lock().unwrap().iter().any(|url| url == "/404"),
                "{:?}",
                hook.calls.lock().unwrap()
            );
        }

        #[tokio::test]
        async fn a_failing_404_page_shows_its_error_once_without_looping() {
            let hook = Arc::new(Project404Hook {
                fail_404: true,
                calls: Mutex::new(Vec::new()),
            });
            let router = project_with_404(Some(hook.clone())).await;
            let resp = navigate(&router, "/nope", BROWSER_ACCEPT).await;
            assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
            let body = body_string(resp).await;
            assert!(body.contains("pages/404.tsx: boom"), "{body}");
            assert!(!body.contains("PROJECT_NOT_FOUND"), "{body}");
            assert_eq!(*hook.calls.lock().unwrap(), vec!["/nope", "/404"]);
        }

        /// Renders `/404` the way the dev renderer does: on demand, into
        /// `404.html` under the html root, with the current source.
        struct DiskRender404Hook {
            html_root: PathBuf,
            source: Mutex<&'static str>,
            calls: Mutex<Vec<String>>,
        }

        #[async_trait::async_trait]
        impl crate::render_hook::RenderOnRequestHook for DiskRender404Hook {
            async fn render_if_stale(
                &self,
                url_path: &str,
            ) -> Option<crate::render_hook::RenderFailure> {
                self.calls.lock().unwrap().push(url_path.to_string());
                if url_path == "/404" {
                    let source = *self.source.lock().unwrap();
                    std::fs::write(self.html_root.join("404.html"), source).unwrap();
                }
                None
            }
        }

        /// The dev renderer writes `pages/404.tsx` to `404.html`, and a lazy
        /// start has not rendered it before the first missing page: the
        /// missing page renders it then, and an edit shows on the next one.
        #[tokio::test]
        async fn an_unrendered_404_page_renders_on_demand_from_404_html() {
            let html = tempfile::tempdir().unwrap();
            let hook = Arc::new(DiskRender404Hook {
                html_root: html.path().to_path_buf(),
                source: Mutex::new("<html><body>NOT_FOUND_V1</body></html>"),
                calls: Mutex::new(Vec::new()),
            });
            let fake = FakeRoutes::with(&["/404"]);
            let mut state = test_state();
            state.html_root = html.path().to_path_buf();
            state.dist_root = html.path().to_path_buf();
            let dyn_hook: Arc<dyn crate::render_hook::RenderOnRequestHook> = hook.clone();
            state.render_on_request_hook = Some(Arc::new(RwLock::new(Some(dyn_hook))));
            let router = router_with(state, &fake);
            assert!(!html.path().join("404.html").exists());

            let resp = navigate(&router, "/nope", BROWSER_ACCEPT).await;
            assert_eq!(resp.status(), StatusCode::NOT_FOUND);
            assert_eq!(reason(&resp).as_deref(), Some("not-in-route-table"));
            let body = body_string(resp).await;
            assert!(body.contains("NOT_FOUND_V1"), "{body}");
            assert!(!body.contains("page not in cache"), "{body}");

            *hook.source.lock().unwrap() = "<html><body>NOT_FOUND_V2</body></html>";
            let resp = navigate(&router, "/other", BROWSER_ACCEPT).await;
            assert_eq!(resp.status(), StatusCode::NOT_FOUND);
            let body = body_string(resp).await;
            assert!(body.contains("NOT_FOUND_V2"), "{body}");
            assert_eq!(
                *hook.calls.lock().unwrap(),
                vec!["/nope", "/404", "/other", "/404"]
            );
        }

        #[tokio::test]
        async fn without_a_404_page_the_dev_404_stays() {
            let fake = FakeRoutes::with(&[]);
            let router = router_with(test_state(), &fake);
            let resp = navigate(&router, "/nope", BROWSER_ACCEPT).await;
            assert_eq!(resp.status(), StatusCode::NOT_FOUND);
            assert_eq!(reason(&resp).as_deref(), Some("not-in-route-table"));
            let body = body_string(resp).await;
            assert!(body.contains("page not in cache"), "{body}");
        }

        #[tokio::test]
        async fn a_known_but_unrendered_route_keeps_the_dev_404() {
            let fake = FakeRoutes::with(&["/404", "/pending"]);
            let state = test_state();
            state.pages.insert("/404", PROJECT_404).await;
            let router = router_with(state, &fake);
            let resp = navigate(&router, "/pending", BROWSER_ACCEPT).await;
            assert_eq!(reason(&resp).as_deref(), Some("route-known-not-rendered"));
            let body = body_string(resp).await;
            assert!(!body.contains("PROJECT_NOT_FOUND"), "{body}");
        }
    }
}
