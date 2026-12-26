//! `zfb preview` command — local preview server for built artifacts.
//!
//! This command does no rebuild, no live-reload, and injects no
//! `/__zfb/*` routes. It is a thin preview shell with two modes that
//! match what `zfb build` actually emitted:
//!
//! ## Static-only mode (`adapter: "none"` or omitted)
//!
//! Serves files from the selected output directory (`<project>/dist/` by
//! default) over HTTP at the selected port.
//!
//! Trailing-slash semantics match Workers Static Assets'
//! `html_handling = "auto-trailing-slash"`:
//!
//! - `GET /` → serve `<outdir>/index.html`.
//! - `GET /foo` →
//!   - if `<outdir>/foo` is a regular file, serve it;
//!   - else if `<outdir>/foo/index.html` exists, **301 redirect** to `/foo/`;
//!   - else 404.
//! - `GET /foo/` →
//!   - if `<outdir>/foo/index.html` exists, serve it;
//!   - else 404.
//!
//! Naked directories (no `index.html`) always 404 — never a directory
//! listing. The 404 body is `<outdir>/404.html` if it exists, otherwise a
//! plain `404 Not Found` text response.
//!
//! Cache-Control is `no-store` for v0 — preview is local only and we
//! never want a stale browser cache to mask a real bug.
//!
//! Note: this static-mode redirect is zfb's own axum server issuing a
//! `301`; real Workers Static Assets issues a `307` for the same
//! trailing-slash case. The status code differs, but the redirect
//! *target* and *when-to-redirect* rule match, which is what this mode
//! is for. Adapter mode (below) runs the packaged Worker, so
//! it gets the real `307` there.
//!
//! ## Adapter mode (`adapter: "@takazudo/zfb-adapter-cloudflare"`)
//!
//! Runs the packaged Cloudflare Build Output v1 with the official Vite
//! plugin's local artifact preview server.
//!
//! ## Config wiring
//!
//! Loads `zfb.config.json` (or surfaces a clear "ts not yet supported"
//! error for `zfb.config.ts`) via [`crate::config::load_from_dir`].
//! Port and output-directory resolution layer as "CLI flag > config >
//! built-in default" — the same rule used by `zfb dev`. The preview port
//! defaults to `4321`; `outDir` defaults to `dist`.

use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Router;
use zfb_build::{node_program, resolve_package_bin, AdapterChoice};
use zfb_server::{
    dispatch_plugin, origin_gate, DevMiddlewareSet, HostValidation, PluginDispatchAttempt,
    RedirectOutcome, Redirects, ServerMode,
};

use crate::cli::PreviewArgs;
use crate::commands::resolve::{
    resolve_addr, resolve_host, resolve_outdir_arg, resolve_port, resolve_under_root,
};
use crate::config;
use crate::output;
use crate::process_supervisor::{supervise, ExitKind, SuperviseOptions, SupervisedOutcome};

/// Built-in default port for `zfb preview` when neither the CLI nor the
/// project config supplies one. 4321 keeps `dev` (3000) and `preview`
/// running side-by-side, and matches what npm-side scaffolds expect.
pub(crate) const DEFAULT_PREVIEW_PORT: u16 = 4321;

/// Built-in default host for `zfb preview` when neither the CLI nor the
/// project config supplies one. Mirrors `dev`'s `localhost` default; pass
/// `--host 0.0.0.0` (or set `host` in `zfb.config.json`) to expose the built
/// site to other devices on the LAN.
pub(crate) const DEFAULT_PREVIEW_HOST: &str = "localhost";

/// Adapter package name handled in adapter mode. Only one adapter
/// exists today; if a project configures something else, we error out
/// rather than silently falling through to static-only.
const CLOUDFLARE_ADAPTER: &str = "@takazudo/zfb-adapter-cloudflare";

pub async fn run(args: &PreviewArgs) -> Result<()> {
    // 1. Resolve the project root and load configuration. A missing
    //    config file is fine — `load_from_dir` returns
    //    `Config::default()`. Any *real* error (invalid JSON, an
    //    unsupported `.ts` config) is surfaced via `output::error` by
    //    `main()` after we propagate it.
    let project_root =
        zfb_types::current_dir_long().context("failed to read current working dir")?;
    let cfg = config::load_from_dir(&project_root)
        .await
        .context("failed to load project configuration")?;

    // 2. Select CLI > config/default before resolving against the project
    //    root. Keep the selected value for adapter-warning logic so merely
    //    rooting `dist` does not look like a non-default choice.
    let selected_outdir = resolve_outdir_arg(args.outdir.clone(), &cfg.out_dir);
    let outdir = resolve_under_root(&project_root, &selected_outdir);
    let port = resolve_port(args.port, cfg.port, DEFAULT_PREVIEW_PORT);
    let host = resolve_host(
        args.host.as_deref(),
        cfg.host.as_deref(),
        DEFAULT_PREVIEW_HOST,
    );

    // Hold the scratch directory for the lifetime of either preview mode.
    let scratch = crate::commands::scratch_dir::resolve_from_env(
        &project_root,
        &cfg,
        &outdir,
        args.scratch.scratch_dir.as_deref(),
    )?;

    // 3. Branch on adapter. `AdapterChoice::from_config` validates the
    //    package-name shape, so a typo in `zfb.config.json` surfaces
    //    before starting the Cloudflare preview process.
    let adapter = AdapterChoice::from_config(cfg.adapter.as_deref())
        .context("invalid adapter in zfb.config.json")?;

    match adapter {
        AdapterChoice::None => {
            if !outdir.exists() {
                anyhow::bail!("{} does not exist — run zfb build first", outdir.display());
            }
            run_static(&project_root, &cfg, &outdir, scratch.layout(), &host, port).await
        }
        AdapterChoice::Package(pkg) if pkg == CLOUDFLARE_ADAPTER => {
            if !cfg.plugins.is_empty() {
                output::warn("preview: Cloudflare executes the packaged Worker. ZFB plugin preview middleware is disabled.");
            }
            run_cloudflare_preview(&project_root, &host, port).await
        }
        AdapterChoice::Package(pkg) => anyhow::bail!(
            "preview: adapter {pkg:?} is not supported (only {CLOUDFLARE_ADAPTER:?} today)"
        ),
    }
}

// ---------------------------------------------------------------------------
// Static-only mode
// ---------------------------------------------------------------------------

/// Bind the static preview server and run it until Ctrl+C.
///
/// Wires the same shared plugin-dispatch seam and `_redirects` engine
/// `zfb dev` uses (issue #1545 / epic #1541 Preview Parity) onto the
/// bespoke static router: plugin dev-middleware (registered via
/// `previewMiddleware`, not `devMiddleware`) takes priority, then
/// `_redirects`, then the pre-existing static-file waterfall. Unlike
/// `zfb dev`, `preBuild` never fires here — preview does no rebuild, so
/// there is nothing for a pre-build hook to run before.
async fn run_static(
    project_root: &Path,
    cfg: &config::Config,
    dist_root: &Path,
    scratch: &zfb_types::ScratchLayout,
    host: &str,
    port: u16,
) -> Result<()> {
    let addr: SocketAddr = resolve_addr(host, port)?;

    // Issue #931: the preview server gets the same Host-header
    // allowlist guard as `zfb dev` — a no-op for the default loopback
    // bind, enforced (with Preview-mode generic 403 bodies) when the
    // user exposes the built site to the LAN. Built before the router so
    // both the outer Host-header layer AND the plugin leg's inner Origin
    // gate (issue #1545) share one instance.
    let host_validation = HostValidation::for_bind(
        addr.ip(),
        Some(host),
        &cfg.allowed_hosts,
        ServerMode::Preview,
    );

    // Plugin lifecycle (#1542 / #1545): spawn the host only if the
    // project has a resolved plugin module (plugin-less projects stay
    // zero-cost — no Node subprocess), run `setup(ctx)` with
    // `ctx.command === "preview"`, then register `previewMiddleware`
    // handlers.
    let plugin_host = crate::commands::plugins::maybe_spawn_host(cfg).await?;
    let cfg_json = serde_json::to_value(cfg)
        .context("plugin lifecycle: serialise config for preview setup ctx")?;
    let plugin_scratch_dir = scratch.plugin_scratch_dir();
    zfb_build::run_preview_setup(
        plugin_host.as_ref(),
        project_root,
        &plugin_scratch_dir,
        &cfg_json,
    )
    .await
    .context("preview setup lifecycle hook")?;
    let plugin_set = if let Some(h) = plugin_host.as_ref() {
        crate::commands::plugins::build_dev_middleware_set(
            h,
            project_root,
            &plugin_scratch_dir,
            cfg,
            ServerMode::Preview,
        )
        .await?
    } else {
        None
    };

    // `_redirects` engine (#1543 engine / #1545 wiring): loaded ONCE from
    // the output root at boot — static preview does no rebuild/watch, so
    // there is nothing that would ever invalidate a cached parse.
    let redirects = load_redirects(dist_root);

    let app = build_static_router_full(
        dist_root.to_path_buf(),
        plugin_set,
        redirects,
        host_validation.clone(),
    );
    let app = zfb_server::apply_host_validation_layer(app, host_validation);
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| super::server_bind::bind_error(e, "preview", addr))?;

    // Issue #1545: announce the ACTUAL bound port, not the requested one —
    // with `--port 0` the OS picks an ephemeral port, and printing the
    // literal `0` makes the banner unparseable for callers that need to
    // discover the port (mirrors `zfb dev`'s fix, #1018). For a fixed port
    // the two values are identical, so existing UX is unchanged.
    let bound_port = listener.local_addr().map(|a| a.port()).unwrap_or(port);

    // Same Local/Network banner as `zfb dev` (#487): when bound to an
    // unspecified host (`0.0.0.0`/`::`) this enumerates LAN-reachable URLs
    // instead of printing a bare, unusable `http://0.0.0.0:PORT`.
    output::ready_with_interfaces("http", host, bound_port);

    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            // Ignore the result — we want to fall through to a clean
            // exit whether ctrl_c succeeded or the signal handler
            // errored out.
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .context("preview server failed")?;

    // Tear down the plugin host before exit so its Node subprocess
    // doesn't outlive `zfb preview` (mirrors `zfb dev`'s shutdown).
    if let Some(h) = plugin_host {
        let _ = h.shutdown().await;
    }

    Ok(())
}

/// Read and parse `<dist_root>/_redirects`, if present. A missing file
/// yields an empty rule set; [`Redirects::parse`] never fails on a
/// malformed one either — a broken `_redirects` file must never block
/// preview from starting (see the module docs on `zfb_server::redirects`).
fn load_redirects(dist_root: &Path) -> Redirects {
    match std::fs::read_to_string(dist_root.join("_redirects")) {
        Ok(contents) => Redirects::parse(&contents),
        Err(_) => Redirects::default(),
    }
}

/// Shared state passed to the fallback handler. Cheap to clone — the
/// heavier fields (`plugins`, `redirects`, `host_validation`) are
/// themselves cheap-to-clone handles over `Arc`-backed data.
#[derive(Clone)]
struct StaticState {
    dist_root: PathBuf,
    /// Plugin dev-middleware registrations + dispatcher (issue #1545).
    /// `None` for a plugin-less project or when no plugin registered
    /// `previewMiddleware` — matches dev's zero-cost posture.
    plugins: Option<DevMiddlewareSet>,
    /// Parsed `_redirects` rules, loaded once at boot. Empty
    /// (`Redirects::default()`) when the project has no `_redirects`
    /// file — [`Redirects::is_empty`] short-circuits the match attempt.
    redirects: Redirects,
    /// Host/Origin allowlist shared with the outer
    /// `apply_host_validation_layer` — needed here too so the plugin
    /// leg's `origin_gate` call enforces the same posture (issue #931
    /// parity with dev).
    host_validation: HostValidation,
}

/// Build the router used in static-only mode with no plugin or
/// `_redirects` wiring. Test-only (issue #1545 folded the production path
/// into [`build_static_router_full`], called from [`run_static`]) — kept
/// as a convenience so the many existing plugin/redirects-agnostic tests
/// don't need to spell out three `None`/default arguments each.
#[cfg(test)]
pub(crate) fn build_static_router(dist_root: PathBuf) -> Router {
    build_static_router_full(
        dist_root,
        None,
        Redirects::default(),
        HostValidation::disabled(),
    )
}

/// Build the full static-preview router: plugin dev-middleware +
/// `_redirects` + the static-file waterfall, all behind the shared 2 MiB
/// body cap (issue #1544/#1545 parity with `zfb dev`).
fn build_static_router_full(
    dist_root: PathBuf,
    plugins: Option<DevMiddlewareSet>,
    redirects: Redirects,
    host_validation: HostValidation,
) -> Router {
    Router::new()
        .fallback(static_fallback)
        .with_state(StaticState {
            dist_root,
            plugins,
            redirects,
            host_validation,
        })
        .layer(zfb_server::body_limit_layer())
}

/// One handler covering every path. Easier than wiring `/`, `/*path`
/// separately because we want identical behaviour for both. `body` is
/// last per axum's extractor-ordering rule for body-consuming extractors.
async fn static_fallback(
    State(state): State<StaticState>,
    method: Method,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Response {
    serve_preview_request(&state, &method, &headers, &uri, body).await
}

/// Dispatch one request through the full preview pipeline (issue #1545).
/// Ordering mirrors `zfb dev`'s `serve_page`: plugin dev-middleware
/// (registered via `previewMiddleware`) takes priority over everything
/// else — including `_redirects` — via the shared seam
/// ([`dispatch_plugin`]) so Origin-gating, the 2 MiB body cap, and
/// generic-vs-verbose error bodies are byte-identical to dev. A plugin
/// returning passthrough (or no plugin claiming the URL) falls through
/// to `_redirects`, then the static-file waterfall.
async fn serve_preview_request(
    state: &StaticState,
    method: &Method,
    headers: &HeaderMap,
    uri: &Uri,
    body: Bytes,
) -> Response {
    let url_path = uri.path();

    if let Some(set) = state.plugins.as_ref() {
        if let Some(reg) = set.find_match(url_path) {
            // Issue #931: cross-origin non-GET requests must not reach
            // plugin handlers when the server is LAN-exposed.
            if let Some(resp) = origin_gate(&state.host_validation, method, headers) {
                return resp;
            }
            match dispatch_plugin(
                set,
                reg,
                uri.path_and_query().map_or(url_path, |pq| pq.as_str()),
                method,
                headers,
                &body,
                ServerMode::Preview,
            )
            .await
            {
                PluginDispatchAttempt::Responded(resp) => return resp,
                PluginDispatchAttempt::Passthrough => {}
                PluginDispatchAttempt::Errored(resp) => return resp,
            }
        }
    }

    // `_redirects` and the static-file waterfall below only understand
    // GET/HEAD (mirrors real Workers Static Assets, which only ever
    // probes the asset layer for GET/HEAD). A non-GET request no plugin
    // claimed 405s here rather than falling through to a 404, mirroring
    // dev's page-cache-fallback method policy.
    if !matches!(*method, Method::GET | Method::HEAD) {
        return method_not_allowed_get_head();
    }

    if !state.redirects.is_empty() {
        if let Some(outcome) = state
            .redirects
            .match_request(url_path, uri.query(), method.as_str())
        {
            return match outcome {
                RedirectOutcome::Redirect { status, location } => {
                    redirect_with_status(status, &location)
                }
                RedirectOutcome::Rewrite { target } => {
                    // The rewrite target may carry its own literal query
                    // string (from the `_redirects` rule text itself, not
                    // the original request's — the engine's contract is
                    // that a rewrite never carries the request's query
                    // forward, see `zfb_server::redirects`' module docs).
                    let (path, query) = match target.split_once('?') {
                        Some((p, q)) => (p, Some(q)),
                        None => (target.as_str(), None),
                    };
                    serve_static(&state.dist_root, path, query).await
                }
            };
        }
    }

    serve_static(&state.dist_root, url_path, uri.query()).await
}

/// Build the `405 Method Not Allowed` served when a non-GET/HEAD request
/// reaches the static waterfall without a plugin claiming it. Mirrors
/// `zfb dev`'s page-cache-fallback policy (`zfb_server::routes`).
fn method_not_allowed_get_head() -> Response {
    Response::builder()
        .status(StatusCode::METHOD_NOT_ALLOWED)
        .header(header::ALLOW, HeaderValue::from_static("GET, HEAD"))
        .header(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))
        .body(Body::empty())
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Build a redirect response for a `_redirects` engine match, using
/// whatever status the matched rule specified (301/302/303/307/308 — a
/// `200` rule becomes [`RedirectOutcome::Rewrite`] and never reaches
/// here). Falls back to 302 if `status` is somehow outside that set —
/// defensive only, [`Redirects::match_request`] never produces one.
fn redirect_with_status(status: u16, target: &str) -> Response {
    let code = StatusCode::from_u16(status).unwrap_or(StatusCode::FOUND);
    // R14 (#5278): never turn an unsendable target into `Location: /`.
    let Ok(location) = HeaderValue::try_from(target) else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("_redirects: the target {target:?} cannot be sent as a Location header"),
        )
            .into_response();
    };
    Response::builder()
        .status(code)
        .header(header::LOCATION, location)
        .body(Body::empty())
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Apply the Workers-Static-Assets-style routing rule to a request,
/// then either serve a file, redirect, or 404.
///
/// `query` is the raw (already percent-encoded) query string from the
/// request URI, if any. It is appended verbatim to redirect targets so
/// that `/m?c=1a` → `301 /m/?c=1a` rather than silently dropping
/// the query.
async fn serve_static(dist_root: &Path, url_path: &str, query: Option<&str>) -> Response {
    match resolve_static(dist_root, url_path) {
        Resolution::File(path) => serve_file(&path, dist_root).await,
        Resolution::Redirect(target) => {
            let target = match query {
                Some(q) if !q.is_empty() => format!("{target}?{q}"),
                _ => target,
            };
            redirect_response(&target)
        }
        Resolution::NotFound => not_found_response(dist_root).await,
    }
}

/// Outcome of applying the routing rule to a URL path. Pure value type
/// so the rule can be unit-tested without touching axum or tokio.
#[derive(Debug, PartialEq, Eq)]
enum Resolution {
    /// Serve this file. Always under `dist_root` thanks to the
    /// sanitiser.
    File(PathBuf),
    /// 301-redirect the client to this URL path. Used when `/foo` is
    /// actually a directory (`/foo/index.html`).
    Redirect(String),
    /// Neither a file nor a directory-with-index matched. Caller
    /// returns the project's `404.html` when one exists.
    NotFound,
}

/// Resolve a URL path against `dist_root` per the rules in the module
/// doc comment. Pure of side effects beyond `is_file` filesystem
/// probes — no I/O on the file body itself.
fn resolve_static(dist_root: &Path, url_path: &str) -> Resolution {
    if !is_safe_path(url_path) {
        return Resolution::NotFound;
    }

    let clean = url_path.trim_matches('/');
    let has_trailing = url_path.is_empty() || url_path.ends_with('/');
    if clean.is_empty() {
        return probe_static(dist_root, clean, has_trailing, url_path);
    }

    // Generated pages and public files both use their decoded filesystem
    // names (#5154). Decode each URL component exactly once, so `%2F` stays
    // inside its component (and is rejected) instead of becoming a separator.
    let mut decoded = PathBuf::new();
    for segment in clean.split('/') {
        let bytes = super::dev::percent_decode_bytes(segment.as_bytes());
        let Ok(name) = std::str::from_utf8(&bytes) else {
            return Resolution::NotFound;
        };
        if !matches!(
            Path::new(name).components().next(),
            Some(Component::Normal(_))
        ) || name.contains(['/', '\\', '\0'])
        {
            return Resolution::NotFound;
        }
        decoded.push(name);
    }
    probe_static(dist_root, &decoded, has_trailing, url_path)
}

fn probe_static(
    dist_root: &Path,
    clean: impl AsRef<Path>,
    has_trailing: bool,
    url_path: &str,
) -> Resolution {
    let clean = clean.as_ref();
    if clean == Path::new("_redirects") {
        return Resolution::NotFound;
    }
    if clean.as_os_str().is_empty() {
        // Root: serve dist/index.html or 404.
        let idx = dist_root.join("index.html");
        return if idx.is_file() {
            Resolution::File(idx)
        } else {
            Resolution::NotFound
        };
    }

    let candidate_file = dist_root.join(clean);
    let candidate_index = candidate_file.join("index.html");

    if has_trailing {
        // `/foo/` only matches a directory with an index.
        if candidate_index.is_file() {
            return Resolution::File(candidate_index);
        }
        return Resolution::NotFound;
    }

    // `/foo`: try file first, then directory-with-index (redirect),
    // else 404.
    if candidate_file.is_file() {
        return Resolution::File(candidate_file);
    }
    if candidate_index.is_file() {
        return Resolution::Redirect(format!("/{}/", url_path.trim_matches('/')));
    }
    Resolution::NotFound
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
/// Deliberately sync (`std::fs`) — the preview server's request volume
/// is tiny and the syscall is cheap; the dev server's async twin lives
/// in `zfb-server::routes`.
fn resolve_within_root(path: &Path, root: &Path) -> Option<std::path::PathBuf> {
    let canonical_root = std::fs::canonicalize(root).ok()?;
    let canonical_path = std::fs::canonicalize(path).ok()?;
    canonical_path
        .starts_with(&canonical_root)
        .then_some(canonical_path)
}

/// Reject path traversal and Windows-style absolute components.
///
/// Empty / root paths are accepted and routed by the caller. We only
/// look at semantic [`Component`] kinds — `Component::ParentDir`
/// (`..`) is the only one that escapes `dist_root`. Backslash-bearing
/// segments are rejected too: on Windows they would be interpreted as
/// path separators and could escape; on Unix they're nonsensical.
fn is_safe_path(url_path: &str) -> bool {
    let stripped = url_path.trim_start_matches('/');
    if stripped.is_empty() {
        return true;
    }
    if stripped.contains('\0') {
        return false;
    }
    // Check the raw URL before `Path` parsing: on Windows `\` is a
    // separator, so `foo\bar` would otherwise become two safe components.
    if stripped.contains('\\') {
        return false;
    }
    let p = Path::new(stripped);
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
            // Any of these means the URL tried to escape the project
            // root. ParentDir is the obvious one; the rest only ever
            // arise on Windows-shaped inputs and are equally unwanted.
            Component::ParentDir | Component::Prefix(_) | Component::RootDir => return false,
        }
    }
    true
}

/// Read `path` from disk and turn it into an `OK` response with a
/// derived `Content-Type`. On read failure we fall through to the 404
/// path so a vanished file behaves like a missing one.
///
/// Before reading, we canonicalize `path` and verify it still lives
/// inside `dist_root` — a symlink planted inside the selected output
/// directory that points outside the root would otherwise be followed
/// silently. Canonicalize errors (broken symlink, missing file) are treated
/// as not-found. The read and content-type derivation use the canonical path
/// so a symlink swap between check and read cannot escape the root.
async fn serve_file(path: &Path, dist_root: &Path) -> Response {
    let Some(resolved) = resolve_within_root(path, dist_root) else {
        return not_found_response(dist_root).await;
    };
    let bytes = match tokio::fs::read(&resolved).await {
        Ok(b) => b,
        Err(_) => return not_found_response(dist_root).await,
    };
    let ct = content_type_for_path(&resolved);
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, ct)
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(bytes))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Build a 301 response pointing at `target`. The Location header is
/// validated; if the value is somehow not header-safe (it should be —
/// we only ever construct it from sanitised paths) we fall back to
/// `/`.
fn redirect_response(target: &str) -> Response {
    let location = HeaderValue::try_from(target).unwrap_or_else(|_| HeaderValue::from_static("/"));
    Response::builder()
        .status(StatusCode::MOVED_PERMANENTLY)
        .header(header::LOCATION, location)
        .body(Body::empty())
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Serve `<outdir>/404.html` if present, else a plain text 404 body.
async fn not_found_response(dist_root: &Path) -> Response {
    let candidate = dist_root.join("404.html");
    if candidate.is_file() {
        if let Ok(bytes) = tokio::fs::read(&candidate).await {
            return Response::builder()
                .status(StatusCode::NOT_FOUND)
                .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                .header(header::CACHE_CONTROL, "no-store")
                .body(Body::from(bytes))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
        }
    }
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from("404 Not Found"))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Map a file path to a `Content-Type` value by delegating to the canonical
/// [`zfb_server::content_type_for_extension`] helper. That helper handles the
/// same pragmatic extension set (HTML, CSS, JS, JSON, SVG, images, fonts,
/// wasm, …) with `mime_guess` as a catch-all fallback; keeping preview on the
/// same code path avoids the two tables drifting over time.
fn content_type_for_path(path: &Path) -> String {
    // Extract the extension without allocating when there is none.
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    zfb_server::content_type_for_extension(ext)
}

// ---------------------------------------------------------------------------
// Adapter mode (Cloudflare)
// ---------------------------------------------------------------------------

fn ensure_cloudflare_output(project_root: &Path) -> Result<()> {
    if !project_root.join("cloudflare.config.ts").is_file() {
        anyhow::bail!(
            "preview: Cloudflare projects require cloudflare.config.ts. \
             Convert the old Wrangler configuration with `pnpm exec cf migrate` and follow the ZFB Cloudflare guide."
        );
    }
    if !project_root
        .join(".cloudflare/output/v1/config.json")
        .is_file()
    {
        anyhow::bail!(
            "preview: Cloudflare Build Output is missing. Run `zfb build` and \
             `pnpm exec zfb-adapter-cloudflare package --mode preview` first."
        );
    }
    Ok(())
}

async fn run_cloudflare_preview(project_root: &Path, host: &str, port: u16) -> Result<()> {
    ensure_cloudflare_output(project_root)?;
    output::info(format!(
        "preview: handing off packaged Cloudflare output to zfb-adapter-cloudflare preview (host {host}, port {port})"
    ));
    let outcome = supervise(
        build_cloudflare_command(project_root, host, port)?,
        SuperviseOptions::default(),
    )
    .await
    .context(
        "running `node <zfb-adapter-cloudflare bin> preview`; install Node.js and the local Cloudflare adapter",
    )?;
    cloudflare_result(outcome)
}

fn cloudflare_result(outcome: SupervisedOutcome) -> Result<()> {
    if let Some(signal) = outcome.forwarded {
        return Err(crate::SilentExit(128 + signal).into());
    }
    match outcome.exit {
        ExitKind::Exited(0) => Ok(()),
        ExitKind::Exited(code) => {
            anyhow::bail!("zfb-adapter-cloudflare preview exited with status {code}. Check that the local adapter is installed and the Cloudflare Build Output is valid.")
        }
        ExitKind::Signaled(signal) if is_shutdown_signal(signal) => {
            Err(crate::SilentExit(128 + signal).into())
        }
        ExitKind::Signaled(signal) => {
            anyhow::bail!("zfb-adapter-cloudflare preview exited with signal {signal}")
        }
    }
}

#[cfg(unix)]
fn is_shutdown_signal(signal: i32) -> bool {
    matches!(signal, libc::SIGINT | libc::SIGTERM | libc::SIGHUP)
}

#[cfg(not(unix))]
fn is_shutdown_signal(_signal: i32) -> bool {
    false
}

/// Starts the adapter's declared bin with `node` directly (no pnpm), matching
/// the adapter step of `zfb build`.
fn build_cloudflare_command(
    project_root: &Path,
    host: &str,
    port: u16,
) -> Result<tokio::process::Command> {
    let script = resolve_package_bin(CLOUDFLARE_ADAPTER, project_root)?;
    let mut cmd = tokio::process::Command::new(node_program());
    let host = if host == DEFAULT_PREVIEW_HOST {
        "127.0.0.1"
    } else {
        host
    };
    cmd.arg(script)
        .args(["preview", "--host", host, "--port"])
        .arg(port.to_string())
        .current_dir(project_root);
    Ok(cmd)
}

// ---------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    use axum::body::to_bytes;
    use axum::http::{Request, StatusCode};
    use std::fs;
    use tempfile::TempDir;

    #[cfg(unix)]
    #[test]
    fn cloudflare_outcome_maps_exits_and_signals() {
        let outcome = |exit, forwarded| SupervisedOutcome { exit, forwarded };
        assert!(cloudflare_result(outcome(ExitKind::Exited(0), None)).is_ok());
        let error = cloudflare_result(outcome(ExitKind::Exited(7), None)).unwrap_err();
        assert!(error
            .to_string()
            .contains("zfb-adapter-cloudflare preview exited"));
        assert!(error.downcast_ref::<crate::SilentExit>().is_none());

        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            for exit in [
                ExitKind::Exited(0),
                ExitKind::Exited(7),
                ExitKind::Signaled(signal),
            ] {
                let error = cloudflare_result(outcome(exit, Some(signal))).unwrap_err();
                assert_eq!(
                    error.downcast_ref::<crate::SilentExit>().unwrap().0,
                    128 + signal
                );
            }
            let error = cloudflare_result(outcome(ExitKind::Signaled(signal), None)).unwrap_err();
            assert_eq!(
                error.downcast_ref::<crate::SilentExit>().unwrap().0,
                128 + signal
            );
        }
        for signal in [libc::SIGKILL, libc::SIGSEGV] {
            let error = cloudflare_result(outcome(ExitKind::Signaled(signal), None)).unwrap_err();
            assert!(error
                .to_string()
                .contains("zfb-adapter-cloudflare preview exited"));
            assert!(error.downcast_ref::<crate::SilentExit>().is_none());
        }
    }
    use tower::ServiceExt;

    // ---- path safety ---------------------------------------------------

    #[test]
    fn is_safe_path_accepts_simple_paths() {
        assert!(is_safe_path("/"));
        assert!(is_safe_path(""));
        assert!(is_safe_path("/foo"));
        assert!(is_safe_path("/foo/"));
        assert!(is_safe_path("/foo/bar/baz.html"));
        assert!(is_safe_path("/assets/app.js"));
    }

    #[test]
    fn is_safe_path_rejects_parent_traversal() {
        assert!(!is_safe_path("/../etc/passwd"));
        assert!(!is_safe_path("/foo/../../etc"));
        assert!(!is_safe_path("/.."));
    }

    #[test]
    fn is_safe_path_rejects_nul_and_backslash() {
        assert!(!is_safe_path("/foo\0bar"));
        assert!(!is_safe_path("/foo\\bar"));
    }

    // ---- routing rule (resolve_static) --------------------------------

    /// Build a fixture dist tree:
    ///
    /// ```text
    /// dist/
    ///   index.html
    ///   404.html
    ///   about/
    ///     index.html
    ///   blog/
    ///     post.html
    ///   assets/
    ///     app.js
    /// ```
    fn fixture_dist() -> TempDir {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        fs::write(root.join("index.html"), "<h1>home</h1>").unwrap();
        fs::write(root.join("404.html"), "<h1>missing</h1>").unwrap();
        fs::create_dir_all(root.join("about")).unwrap();
        fs::write(root.join("about").join("index.html"), "<h1>about</h1>").unwrap();
        fs::create_dir_all(root.join("blog")).unwrap();
        fs::write(root.join("blog").join("post.html"), "<h1>post</h1>").unwrap();
        fs::create_dir_all(root.join("assets")).unwrap();
        fs::write(root.join("assets").join("app.js"), "console.log('x');").unwrap();
        dir
    }

    #[test]
    fn resolve_root_serves_index_html() {
        let dist = fixture_dist();
        let res = resolve_static(dist.path(), "/");
        assert_eq!(res, Resolution::File(dist.path().join("index.html")));
    }

    /// #5154: output lives under decoded names; the request is decoded once
    /// per component. The encoded spelling on disk is never consulted, and
    /// `%2F` never becomes a separator.
    #[test]
    fn resolves_decoded_names_and_preserves_redirect_url() {
        let dist = tempfile::tempdir().unwrap();
        for (directory, contents) in [
            ("a%20b", "stale encoded"),
            ("a b", "decoded"),
            ("café", "accented"),
            ("%41", "literal percent"),
            ("a", "parent"),
        ] {
            let directory = dist.path().join(directory);
            fs::create_dir_all(&directory).unwrap();
            fs::write(directory.join("index.html"), contents).unwrap();
        }
        fs::create_dir_all(dist.path().join("a/b")).unwrap();
        fs::write(dist.path().join("a/b/index.html"), "nested").unwrap();
        assert_eq!(
            resolve_static(dist.path(), "/a%20b/"),
            Resolution::File(dist.path().join("a b/index.html"))
        );
        assert_eq!(
            resolve_static(dist.path(), "/caf%C3%A9/"),
            Resolution::File(dist.path().join("café/index.html"))
        );
        assert_eq!(
            resolve_static(dist.path(), "/%2541/"),
            Resolution::File(dist.path().join("%41/index.html"))
        );
        assert_eq!(
            resolve_static(dist.path(), "/a%2520b/"),
            Resolution::File(dist.path().join("a%20b/index.html")),
            "only a literal-percent name matches the double-encoded spelling"
        );
        assert_eq!(
            resolve_static(dist.path(), "/caf%25C3%25A9/"),
            Resolution::NotFound,
            "the double-encoded spelling no longer reaches the page"
        );
        assert_eq!(resolve_static(dist.path(), "/a%2Fb/"), Resolution::NotFound);
        assert_eq!(
            resolve_static(dist.path(), "/a%20b"),
            Resolution::Redirect("/a%20b/".into())
        );
        fs::write(dist.path().join("_redirects"), "reserved").unwrap();
        assert_eq!(
            resolve_static(dist.path(), "/%5Fredirects"),
            Resolution::NotFound
        );
    }

    #[test]
    fn resolve_directory_with_index_redirects_when_no_trailing_slash() {
        let dist = fixture_dist();
        let res = resolve_static(dist.path(), "/about");
        assert_eq!(res, Resolution::Redirect("/about/".to_string()));
    }

    #[test]
    fn resolve_directory_with_index_serves_index_when_trailing_slash() {
        let dist = fixture_dist();
        let res = resolve_static(dist.path(), "/about/");
        assert_eq!(
            res,
            Resolution::File(dist.path().join("about").join("index.html"))
        );
    }

    #[test]
    fn resolve_regular_file_served_directly() {
        let dist = fixture_dist();
        let res = resolve_static(dist.path(), "/blog/post.html");
        assert_eq!(
            res,
            Resolution::File(dist.path().join("blog").join("post.html"))
        );
    }

    #[test]
    fn resolve_asset_file_served_directly() {
        let dist = fixture_dist();
        let res = resolve_static(dist.path(), "/assets/app.js");
        assert_eq!(
            res,
            Resolution::File(dist.path().join("assets").join("app.js"))
        );
    }

    #[test]
    fn resolve_naked_directory_without_index_404s() {
        let dist = fixture_dist();
        // `blog/` has post.html but no index.html — must 404, NOT
        // produce a directory listing.
        let res = resolve_static(dist.path(), "/blog/");
        assert_eq!(res, Resolution::NotFound);
        let res2 = resolve_static(dist.path(), "/blog");
        assert_eq!(res2, Resolution::NotFound);
    }

    #[test]
    fn resolve_missing_route_404s() {
        let dist = fixture_dist();
        assert_eq!(resolve_static(dist.path(), "/nope"), Resolution::NotFound);
        assert_eq!(resolve_static(dist.path(), "/nope/"), Resolution::NotFound);
        assert_eq!(
            resolve_static(dist.path(), "/foo/bar/baz"),
            Resolution::NotFound
        );
    }

    #[test]
    fn resolve_traversal_attempts_404() {
        let dist = fixture_dist();
        assert_eq!(
            resolve_static(dist.path(), "/../etc/passwd"),
            Resolution::NotFound
        );
        assert_eq!(
            resolve_static(dist.path(), "/about/../../escape"),
            Resolution::NotFound
        );
    }

    #[test]
    fn resolve_root_404_when_index_missing() {
        // Empty dist → root becomes 404. The HTTP-side 404.html
        // fallback is exercised in the handler test below.
        let dir = TempDir::new().unwrap();
        assert_eq!(resolve_static(dir.path(), "/"), Resolution::NotFound);
    }

    // ---- content type --------------------------------------------------

    #[test]
    fn content_type_for_known_extensions() {
        assert_eq!(
            content_type_for_path(Path::new("foo.html")),
            "text/html; charset=utf-8"
        );
        assert_eq!(
            content_type_for_path(Path::new("foo.css")),
            "text/css; charset=utf-8"
        );
        assert_eq!(
            content_type_for_path(Path::new("foo.js")),
            "application/javascript; charset=utf-8"
        );
        assert_eq!(content_type_for_path(Path::new("foo.svg")), "image/svg+xml");
        assert_eq!(content_type_for_path(Path::new("foo.png")), "image/png");
        assert_eq!(
            content_type_for_path(Path::new("foo.wasm")),
            "application/wasm"
        );
    }

    #[test]
    fn content_type_for_unknown_extension_falls_back_to_octet_stream() {
        assert_eq!(
            content_type_for_path(Path::new("foo.bin")),
            "application/octet-stream"
        );
        assert_eq!(
            content_type_for_path(Path::new("noext")),
            "application/octet-stream"
        );
    }

    // ---- end-to-end handler tests via tower::oneshot ------------------
    //
    // These do NOT bind a port. We stand the router up in-process and
    // drive it with `tower::ServiceExt::oneshot`, which calls the
    // handler directly over a `Service<Request>` boundary — same as
    // `zfb-server`'s route tests.

    async fn body_string(resp: Response) -> String {
        let bytes = to_bytes(resp.into_body(), 1_000_000).await.unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    async fn body_bytes(resp: Response) -> Vec<u8> {
        let bytes = to_bytes(resp.into_body(), 1_000_000).await.unwrap();
        bytes.to_vec()
    }

    #[tokio::test]
    async fn handler_serves_root_index() {
        let dist = fixture_dist();
        let router = build_static_router(dist.path().to_path_buf());

        let resp = router
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert_eq!(ct, "text/html; charset=utf-8");
        assert!(body_string(resp).await.contains("home"));
    }

    #[tokio::test]
    async fn handler_redirects_directory_without_trailing_slash() {
        let dist = fixture_dist();
        let router = build_static_router(dist.path().to_path_buf());

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/about")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::MOVED_PERMANENTLY);
        let location = resp
            .headers()
            .get(header::LOCATION)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert_eq!(location, "/about/");
    }

    #[tokio::test]
    async fn handler_redirects_directory_with_query_string() {
        // GET /about?c=1a (no trailing slash, dist/about/index.html exists)
        // must redirect to /about/?c=1a — query string must be preserved
        // exactly (verbatim, no re-encoding).
        let dist = fixture_dist();
        let router = build_static_router(dist.path().to_path_buf());

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/about?c=1a")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::MOVED_PERMANENTLY);
        let location = resp
            .headers()
            .get(header::LOCATION)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert_eq!(
            location, "/about/?c=1a",
            "redirect must carry the query string verbatim (got {location:?})"
        );
    }

    #[tokio::test]
    async fn handler_redirects_directory_no_bare_question_mark_when_no_query() {
        // GET /about (no query) must redirect to /about/ — NOT /about/? (bare ?).
        let dist = fixture_dist();
        let router = build_static_router(dist.path().to_path_buf());

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/about")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::MOVED_PERMANENTLY);
        let location = resp
            .headers()
            .get(header::LOCATION)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert_eq!(
            location, "/about/",
            "no query string means no bare ? in Location (got {location:?})"
        );
    }

    #[tokio::test]
    async fn handler_serves_directory_index_with_trailing_slash() {
        let dist = fixture_dist();
        let router = build_static_router(dist.path().to_path_buf());

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/about/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(body_string(resp).await.contains("about"));
    }

    #[tokio::test]
    async fn handler_serves_regular_file() {
        let dist = fixture_dist();
        let router = build_static_router(dist.path().to_path_buf());

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/assets/app.js")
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
        assert_eq!(ct, "application/javascript; charset=utf-8");
        let body = body_string(resp).await;
        assert!(body.contains("console.log"));
    }

    #[tokio::test]
    async fn handler_404_falls_back_to_project_404_html() {
        let dist = fixture_dist();
        let router = build_static_router(dist.path().to_path_buf());

        let resp = router
            .oneshot(Request::builder().uri("/nope").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert_eq!(ct, "text/html; charset=utf-8");
        assert!(body_string(resp).await.contains("missing"));
    }

    #[tokio::test]
    async fn handler_404_uses_plain_text_when_no_404_html() {
        // A dist tree without the project's own 404.html should fall
        // back to the plain-text body so users still see a clear
        // signal in the browser.
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("index.html"), "<h1>hi</h1>").unwrap();
        let router = build_static_router(dir.path().to_path_buf());

        let resp = router
            .oneshot(Request::builder().uri("/nope").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert_eq!(ct, "text/plain; charset=utf-8");
        assert!(body_string(resp).await.contains("404"));
    }

    #[tokio::test]
    async fn handler_naked_directory_404s_no_listing() {
        let dist = fixture_dist();
        let router = build_static_router(dist.path().to_path_buf());

        // /blog/ has no index.html — must be a 404, NEVER a directory
        // listing.
        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/blog/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let body = body_string(resp).await;
        // The 404.html fixture body should appear; no list of files.
        assert!(!body.contains("post.html"));
    }

    #[tokio::test]
    async fn handler_traversal_attempts_do_not_serve_real_files() {
        let dist = fixture_dist();
        let router = build_static_router(dist.path().to_path_buf());

        // axum/hyper normalises some traversal attempts before they
        // reach the handler; either way the response must not be a
        // 200 with content from outside dist_root.
        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/../etc/passwd")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_ne!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn handler_serves_binary_file_bytes() {
        // Sanity: we read bytes (not a UTF-8 string) so binary assets
        // round-trip cleanly. Use a small fake PNG header.
        let dir = TempDir::new().unwrap();
        let bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0xff];
        fs::write(dir.path().join("pixel.png"), &bytes).unwrap();
        let router = build_static_router(dir.path().to_path_buf());

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/pixel.png")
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
        assert_eq!(ct, "image/png");
        assert_eq!(body_bytes(resp).await, bytes);
    }

    #[test]
    fn cloudflare_preview_accepts_typed_config_with_or_without_legacy_files() {
        let fixture = TempDir::new().unwrap();
        let root = fixture.path();
        fs::write(root.join("wrangler.toml"), "").unwrap();
        assert!(ensure_cloudflare_output(root)
            .unwrap_err()
            .to_string()
            .contains("cf migrate"));
        fs::write(root.join("cloudflare.config.ts"), "").unwrap();
        assert!(ensure_cloudflare_output(root)
            .unwrap_err()
            .to_string()
            .contains("Build Output is missing"));
        fs::create_dir_all(root.join(".cloudflare/output/v1")).unwrap();
        fs::write(root.join(".cloudflare/output/v1/config.json"), "{}").unwrap();
        ensure_cloudflare_output(root).unwrap();
        fs::remove_file(root.join("wrangler.toml")).unwrap();
        ensure_cloudflare_output(root).unwrap();
    }

    #[test]
    fn cloudflare_preview_forwards_port_and_bind_address() {
        let fixture = TempDir::new().unwrap();
        let root = fixture.path();
        let package = root.join("node_modules").join(CLOUDFLARE_ADAPTER);
        fs::create_dir_all(package.join("bin")).unwrap();
        fs::write(
            package.join("package.json"),
            r#"{"bin":{"zfb-adapter-cloudflare":"./bin/cli.mjs"}}"#,
        )
        .unwrap();
        fs::write(package.join("bin/cli.mjs"), "").unwrap();
        let script = package.join("bin").join("cli.mjs");
        for (host, ip) in [(DEFAULT_PREVIEW_HOST, "127.0.0.1"), ("0.0.0.0", "0.0.0.0")] {
            let command = build_cloudflare_command(root, host, 8788).unwrap();
            assert_eq!(command.as_std().get_program(), node_program().as_os_str());
            assert_eq!(command.as_std().get_current_dir(), Some(root));
            assert_eq!(
                command.as_std().get_args().collect::<Vec<_>>(),
                [
                    script.as_os_str(),
                    "preview".as_ref(),
                    "--host".as_ref(),
                    ip.as_ref(),
                    "--port".as_ref(),
                    "8788".as_ref(),
                ]
            );
        }
    }

    #[test]
    fn cloudflare_preview_reports_a_missing_adapter_with_an_install_command() {
        let fixture = TempDir::new().unwrap();
        let err = build_cloudflare_command(fixture.path(), DEFAULT_PREVIEW_HOST, 8788)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("pnpm add -D @takazudo/zfb-adapter-cloudflare"),
            "{err}"
        );
    }

    // -------------------------------------------------------------------
    // Issue #899 — symlink-containment: symlinks pointing outside the
    // preview dist root must be blocked; legitimate in-root symlinks
    // must keep working.
    // -------------------------------------------------------------------

    /// A symlink inside `dist/` pointing OUTSIDE it must produce a 404
    /// response from the preview server — not serve the target file.
    #[cfg(unix)]
    #[tokio::test]
    async fn preview_rejects_out_of_root_symlink_in_dist() {
        use std::os::unix::fs::symlink;

        let outside = TempDir::new().unwrap();
        fs::write(outside.path().join("secret.txt"), b"secret").unwrap();

        let dist = TempDir::new().unwrap();
        symlink(
            outside.path().join("secret.txt"),
            dist.path().join("escape.txt"),
        )
        .unwrap();

        let router = build_static_router(dist.path().to_path_buf());

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/escape.txt")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_ne!(
            resp.status(),
            StatusCode::OK,
            "out-of-root symlink in preview dist must not be served (got {:?})",
            resp.status()
        );
    }

    /// A symlink inside `dist/` that points to another file WITHIN `dist/`
    /// must be served — legitimate in-root symlinks must keep working.
    #[cfg(unix)]
    #[tokio::test]
    async fn preview_serves_in_root_symlink_in_dist() {
        use std::os::unix::fs::symlink;

        let dist = TempDir::new().unwrap();
        fs::write(dist.path().join("real.html"), b"<h1>real</h1>").unwrap();
        // Symlink inside dist pointing at another file inside dist.
        symlink(
            dist.path().join("real.html"),
            dist.path().join("alias.html"),
        )
        .unwrap();

        let router = build_static_router(dist.path().to_path_buf());

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/alias.html")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "in-root symlink in preview dist must be served"
        );
        let body = body_string(resp).await;
        assert!(
            body.contains("real"),
            "served body must match the symlink target"
        );
    }

    // -------------------------------------------------------------------
    // Issue #1545 — plugin dev-middleware + `_redirects` wiring in static
    // preview, via the shared seam. Mirrors
    // `crates/zfb-server/tests/plugin_middleware_integration.rs` but drives
    // the PREVIEW router (`build_static_router_full`) through
    // `tower::ServiceExt::oneshot` instead of a bound port.
    // -------------------------------------------------------------------

    use async_trait::async_trait;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;
    use zfb_server::{
        DevMiddlewareDispatcher, PluginDispatchError, PluginDispatchOutcome, PluginRegistration,
        PluginRequest, PluginResponse, PluginResponseEncoding,
    };

    /// Test double standing in for a spawned `PluginHost` — no Node
    /// subprocess involved (that round-trip is covered by
    /// `zfb-build::plugin_runner`'s own tests).
    struct StubDispatcher {
        passthrough_handler_id: String,
        response_handler_id: String,
        invocations: AtomicU32,
    }

    impl StubDispatcher {
        fn new(pass: &str, respond: &str) -> Self {
            Self {
                passthrough_handler_id: pass.into(),
                response_handler_id: respond.into(),
                invocations: AtomicU32::new(0),
            }
        }
    }

    #[async_trait]
    impl DevMiddlewareDispatcher for StubDispatcher {
        async fn dispatch(
            &self,
            handler_id: &str,
            request: PluginRequest,
        ) -> Result<PluginDispatchOutcome, PluginDispatchError> {
            self.invocations.fetch_add(1, Ordering::SeqCst);
            if handler_id == self.passthrough_handler_id {
                return Ok(PluginDispatchOutcome::Passthrough);
            }
            if handler_id == self.response_handler_id {
                return Ok(PluginDispatchOutcome::Response(PluginResponse {
                    status: 200,
                    headers: vec![("x-zfb-plugin".into(), "ok".into())],
                    body: format!("plugin saw {} {}", request.method, request.url),
                    body_encoding: PluginResponseEncoding::Utf8,
                }));
            }
            Err(PluginDispatchError {
                plugin: "test".into(),
                message: format!("unknown handler {handler_id}"),
            })
        }
    }

    /// Always-failing dispatcher for the error-body-gating test.
    struct FailingDispatcher;

    #[async_trait]
    impl DevMiddlewareDispatcher for FailingDispatcher {
        async fn dispatch(
            &self,
            _handler_id: &str,
            _request: PluginRequest,
        ) -> Result<PluginDispatchOutcome, PluginDispatchError> {
            Err(PluginDispatchError {
                plugin: "test-fail".into(),
                message: "simulated plugin failure".into(),
            })
        }
    }

    fn plugin_set(
        dispatcher: Arc<dyn DevMiddlewareDispatcher>,
        registrations: Vec<PluginRegistration>,
    ) -> DevMiddlewareSet {
        DevMiddlewareSet {
            registrations: Arc::new(registrations),
            dispatcher,
        }
    }

    #[tokio::test]
    async fn preview_plugin_registered_path_is_served_by_plugin() {
        let dist = fixture_dist();
        let set = plugin_set(
            Arc::new(StubDispatcher::new("h-pass", "h-respond")),
            vec![PluginRegistration {
                path: "/api/echo".into(),
                handler_id: "h-respond".into(),
                plugin: "echo-test".into(),
            }],
        );
        let router = build_static_router_full(
            dist.path().to_path_buf(),
            Some(set),
            Redirects::default(),
            HostValidation::disabled(),
        );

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
        assert_eq!(
            resp.headers()
                .get("x-zfb-plugin")
                .and_then(|h| h.to_str().ok()),
            Some("ok"),
        );
        let body = body_string(resp).await;
        assert!(body.contains("GET /api/echo"), "body: {body}");
    }

    #[tokio::test]
    async fn preview_plugin_passthrough_falls_back_to_static_file() {
        let dist = fixture_dist();
        let set = plugin_set(
            Arc::new(StubDispatcher::new("h-pass", "h-respond")),
            vec![PluginRegistration {
                path: "/blog/post.html".into(),
                handler_id: "h-pass".into(),
                plugin: "passthrough-test".into(),
            }],
        );
        let router = build_static_router_full(
            dist.path().to_path_buf(),
            Some(set),
            Redirects::default(),
            HostValidation::disabled(),
        );

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/blog/post.html")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_string(resp).await;
        assert!(
            body.contains("post"),
            "passthrough must fall through to the static file: {body}"
        );
    }

    #[tokio::test]
    async fn preview_plugin_unregistered_path_skips_dispatch() {
        let dist = fixture_dist();
        let dispatcher = Arc::new(StubDispatcher::new("h-pass", "h-respond"));
        let set = plugin_set(
            dispatcher.clone(),
            vec![PluginRegistration {
                path: "/api".into(),
                handler_id: "h-respond".into(),
                plugin: "scoped".into(),
            }],
        );
        let router = build_static_router_full(
            dist.path().to_path_buf(),
            Some(set),
            Redirects::default(),
            HostValidation::disabled(),
        );

        let resp = router
            .oneshot(Request::builder().uri("/nope").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            dispatcher.invocations.load(Ordering::SeqCst),
            0,
            "dispatcher must not be invoked for a URL no plugin registered"
        );
    }

    #[tokio::test]
    async fn preview_post_to_unregistered_path_returns_405() {
        // Non-GET requests that no plugin claims must 405, not fall
        // through to the (GET/HEAD-only) static waterfall — mirrors
        // `zfb dev`'s page-cache-fallback method policy.
        let dist = fixture_dist();
        let router = build_static_router_full(
            dist.path().to_path_buf(),
            None,
            Redirects::default(),
            HostValidation::disabled(),
        );

        let resp = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/nope")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    #[tokio::test]
    async fn preview_plugin_post_without_origin_is_blocked_when_lan_exposed() {
        // Issue #931 parity: a LAN-exposed preview (non-loopback bind)
        // must reject a cross-origin-shaped non-GET request BEFORE it
        // ever reaches the plugin dispatcher.
        let dist = fixture_dist();
        let dispatcher = Arc::new(StubDispatcher::new("h-pass", "h-respond"));
        let set = plugin_set(
            dispatcher.clone(),
            vec![PluginRegistration {
                path: "/api/echo".into(),
                handler_id: "h-respond".into(),
                plugin: "echo-test".into(),
            }],
        );
        let host_validation = HostValidation::for_bind(
            std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED),
            None,
            &[],
            ServerMode::Preview,
        );
        let router = build_static_router_full(
            dist.path().to_path_buf(),
            Some(set),
            Redirects::default(),
            host_validation,
        );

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
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            dispatcher.invocations.load(Ordering::SeqCst),
            0,
            "the Origin gate must block before the plugin dispatcher is invoked"
        );
    }

    #[tokio::test]
    async fn preview_plugin_error_body_is_generic_not_verbose() {
        // Issue #926 parity: Preview mode must not leak the underlying
        // plugin error text — only Dev mode does that.
        let dist = fixture_dist();
        let set = plugin_set(
            Arc::new(FailingDispatcher),
            vec![PluginRegistration {
                path: "/api/fail".into(),
                handler_id: "h-fail".into(),
                plugin: "test-fail".into(),
            }],
        );
        let router = build_static_router_full(
            dist.path().to_path_buf(),
            Some(set),
            Redirects::default(),
            HostValidation::disabled(),
        );

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/api/fail")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body = body_string(resp).await;
        assert!(
            !body.contains("simulated plugin failure"),
            "preview mode must not leak the plugin error detail in the body; got: {body}"
        );
        assert!(
            body.contains("Internal Server Error"),
            "preview mode must return a generic error body; got: {body}"
        );
    }

    // ---- `_redirects` wiring --------------------------------------------

    #[tokio::test]
    async fn preview_redirects_engine_serves_redirect_outcome() {
        let dist = fixture_dist();
        let redirects = Redirects::parse("/old /about 301\n");
        let router = build_static_router_full(
            dist.path().to_path_buf(),
            None,
            redirects,
            HostValidation::disabled(),
        );

        let resp = router
            .oneshot(Request::builder().uri("/old").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::MOVED_PERMANENTLY);
        let location = resp
            .headers()
            .get(header::LOCATION)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert_eq!(location, "/about");
    }

    /// R14 (#5278): zfb 10.1.0 preview matched the raw path, so `/古い` was a
    /// 404 while a rule written `/%E5%8F%A4` matched.
    #[tokio::test]
    async fn preview_redirects_match_decoded_paths_and_send_encoded_targets() {
        let dist = fixture_dist();
        let redirects = Redirects::parse(
            "/古い /新しい 301\n/v1/* /v2/:splat 301\n/%E5%8F%A4 /moved 301\n/x/* /:splat 301\n",
        );
        let router = build_static_router_full(
            dist.path().to_path_buf(),
            None,
            redirects,
            HostValidation::disabled(),
        );
        for (request, expected) in [
            ("/%E5%8F%A4%E3%81%84", "/%E6%96%B0%E3%81%97%E3%81%84"),
            ("/v1/%E6%97%A5%E6%9C%AC", "/v2/%E6%97%A5%E6%9C%AC"),
            ("/v1/a%20b", "/v2/a%20b"),
            ("/%E5%8F%A4", "/moved"),
            ("/v1/a%3Fb", "/v2/a%3Fb"),
            ("/v1/100%2525", "/v2/100%2525"),
            ("/x/%2Fevil.test", "/%2Fevil.test"),
            (
                "/v1/%E6%97%A5%E6%9C%AC?u=https://x.test/a",
                "/v2/%E6%97%A5%E6%9C%AC?u=https://x.test/a",
            ),
        ] {
            let resp = router
                .clone()
                .oneshot(Request::builder().uri(request).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::MOVED_PERMANENTLY, "{request}");
            let location = resp
                .headers()
                .get(header::LOCATION)
                .and_then(|h| h.to_str().ok())
                .unwrap_or_default()
                .to_string();
            assert_eq!(location, expected, "{request}");
        }
    }

    /// R14: a 200 rewrite serves the file whose name the captured value
    /// spells, escaped `?`, Japanese and spaces included (same as dev).
    #[tokio::test]
    async fn preview_rewrites_serve_files_named_by_escaped_captures() {
        let dist = TempDir::new().unwrap();
        let mut files = vec!["日本.txt", "a b.txt"];
        if cfg!(unix) {
            files.push("a?b.txt");
        }
        for name in &files {
            fs::write(dist.path().join(name), format!("file {name}")).unwrap();
        }
        let router = build_static_router_full(
            dist.path().to_path_buf(),
            None,
            Redirects::parse("/r/* /:splat 200\n"),
            HostValidation::disabled(),
        );
        for (request, name) in [
            ("/r/%E6%97%A5%E6%9C%AC.txt", "日本.txt"),
            ("/r/a%20b.txt", "a b.txt"),
            ("/r/a%3Fb.txt", "a?b.txt"),
        ] {
            if !files.contains(&name) {
                continue;
            }
            let resp = router
                .clone()
                .oneshot(Request::builder().uri(request).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK, "{request}");
            assert_eq!(body_string(resp).await, format!("file {name}"), "{request}");
        }
    }

    #[tokio::test]
    async fn preview_redirects_engine_serves_rewrite_outcome() {
        let dist = fixture_dist();
        let redirects = Redirects::parse("/legacy /blog/post.html 200\n");
        let router = build_static_router_full(
            dist.path().to_path_buf(),
            None,
            redirects,
            HostValidation::disabled(),
        );

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/legacy")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        // A rewrite serves the target's content at 200 — the
        // client-visible URL/status never changes, unlike a redirect.
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_string(resp).await;
        assert!(body.contains("post"), "body: {body}");
    }

    #[tokio::test]
    async fn preview_redirects_no_match_falls_through_to_static_404() {
        let dist = fixture_dist();
        let redirects = Redirects::parse("/old /about 301\n");
        let router = build_static_router_full(
            dist.path().to_path_buf(),
            None,
            redirects,
            HostValidation::disabled(),
        );

        let resp = router
            .oneshot(Request::builder().uri("/nope").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let body = body_string(resp).await;
        assert!(
            body.contains("missing"),
            "a non-matching path must fall through to the project's own 404.html: {body}"
        );
    }

    #[tokio::test]
    async fn preview_hides_the_raw_redirects_config_file() {
        let dist = fixture_dist();
        fs::write(dist.path().join("_redirects"), "/old /about 301\n").unwrap();
        let redirects = load_redirects(dist.path());
        assert_eq!(redirects.len(), 1, "sanity: the file must have parsed");

        let router = build_static_router_full(
            dist.path().to_path_buf(),
            None,
            redirects,
            HostValidation::disabled(),
        );

        let resp = router
            .oneshot(
                Request::builder()
                    .uri("/_redirects")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::NOT_FOUND,
            "the raw _redirects config file must never be servable"
        );
    }
}
