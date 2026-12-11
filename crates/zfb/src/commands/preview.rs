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
//! is for. Adapter mode (below) runs the real Worker via wrangler, so
//! it gets the real `307` there.
//!
//! ## Adapter mode (`adapter: "@takazudo/zfb-adapter-cloudflare"`)
//!
//! Runs the built Worker locally using the project's Cloudflare config.
//! Legacy Wrangler config files select `pnpm exec wrangler dev`.
//! The generated TypeScript config pair selects `pnpm exec cf dev`.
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
use zfb_build::{AdapterChoice, PNPM_PROGRAM};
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

// Re-export from the canonical source so callers that already reference
// `zfb::commands::preview::EXPECTED_WRANGLER_VERSION` keep compiling.
pub use zfb_toolchain_pins::{EXPECTED_WORKERD_VERSION, EXPECTED_WRANGLER_VERSION};

/// Built-in default port for `zfb preview` when neither the CLI nor the
/// project config supplies one. 4321 keeps `dev` (3000) and `preview`
/// running side-by-side, and matches what npm-side scaffolds expect.
const DEFAULT_PREVIEW_PORT: u16 = 4321;

/// Built-in default host for `zfb preview` when neither the CLI nor the
/// project config supplies one. Mirrors `dev`'s `localhost` default; pass
/// `--host 0.0.0.0` (or set `host` in `zfb.config.json`) to expose the built
/// site to other devices on the LAN.
const DEFAULT_PREVIEW_HOST: &str = "localhost";

/// Adapter package name handled in adapter mode. Only one adapter
/// exists today; if a project configures something else, we error out
/// rather than silently falling through to static-only.
const CLOUDFLARE_ADAPTER: &str = "@takazudo/zfb-adapter-cloudflare";

/// Set this env var to `1` to skip the pre-flight wrangler version
/// gate. Intended as an emergency escape hatch (e.g. while a
/// release-engineering bump is mid-flight); not meant for steady-state
/// use.
const SKIP_WRANGLER_VERSION_CHECK_ENV: &str = "ZFB_SKIP_WRANGLER_VERSION_CHECK";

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

    // Verify the output directory exists *before* binding the port so
    // missing-build errors don't leave a half-started server behind.
    if !outdir.exists() {
        anyhow::bail!("{} does not exist — run zfb build first", outdir.display());
    }

    // Hold the scratch directory for the lifetime of either preview mode.
    let scratch = crate::commands::scratch_dir::resolve_from_env(
        &project_root,
        &cfg,
        &outdir,
        args.scratch.scratch_dir.as_deref(),
    )?;

    // 3. Branch on adapter. `AdapterChoice::from_config` validates the
    //    package-name shape, so a typo in `zfb.config.json` surfaces
    //    here rather than as a confusing wrangler-spawn failure later.
    let adapter = AdapterChoice::from_config(cfg.adapter.as_deref())
        .context("invalid adapter in zfb.config.json")?;

    match adapter {
        AdapterChoice::None => {
            run_static(&project_root, &cfg, &outdir, scratch.layout(), &host, port).await
        }
        AdapterChoice::Package(pkg) if pkg == CLOUDFLARE_ADAPTER => {
            let launcher = CloudflareLauncher::discover(&project_root)?;
            let command = launcher.command_name();
            if adapter_outdir_diverges_from_default(&selected_outdir) {
                output::warn(format!(
                    "preview: {command} serves the output directory from your Cloudflare config. ZFB checks that `{}` exists. Point your Cloudflare config at the same directory.",
                    selected_outdir.display()
                ));
            }
            if !cfg.plugins.is_empty() {
                output::warn(format!(
                    "preview: adapter mode hands off to `{command}`. Plugin middleware (devMiddleware/previewMiddleware) is disabled, and Workers Static Assets handles `_redirects`."
                ));
            }
            run_cloudflare_preview(launcher, &project_root, &host, port).await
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
        .with_context(|| format!("failed to bind preview server to {addr}"))?;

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
    let location = HeaderValue::try_from(target).unwrap_or_else(|_| HeaderValue::from_static("/"));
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
    // Generated routes can already use the URL spelling on disk.
    let raw = probe_static(dist_root, clean, has_trailing, url_path);
    if raw != Resolution::NotFound || !clean.contains('%') {
        return raw;
    }

    // Public filenames use their filesystem spelling. Decode each component
    // once, keeping URL separators and the existing containment rules intact.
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

const WRANGLER_CONFIG_FILENAMES: [&str; 3] = ["wrangler.toml", "wrangler.jsonc", "wrangler.json"];
const CLOUDFLARE_TYPED_CONFIG: &str = "cloudflare.config.ts";
const WRANGLER_TYPED_CONFIG: &str = "wrangler.config.ts";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CloudflareLauncher {
    Wrangler,
    Cf,
}

impl CloudflareLauncher {
    fn discover(project_root: &Path) -> Result<Self> {
        if WRANGLER_CONFIG_FILENAMES
            .iter()
            .any(|name| project_root.join(name).is_file())
        {
            return Ok(Self::Wrangler);
        }

        let has_cloudflare = project_root.join(CLOUDFLARE_TYPED_CONFIG).is_file();
        let has_wrangler = project_root.join(WRANGLER_TYPED_CONFIG).is_file();
        let (present, missing) = match (has_cloudflare, has_wrangler) {
            (true, true) => return Ok(Self::Cf),
            (false, false) => return Err(missing_cloudflare_config(project_root)),
            (true, false) => (CLOUDFLARE_TYPED_CONFIG, WRANGLER_TYPED_CONFIG),
            (false, true) => (WRANGLER_TYPED_CONFIG, CLOUDFLARE_TYPED_CONFIG),
        };
        anyhow::bail!(
            "preview: found {present} in {}, but missing its companion {missing}. \
             Restore the generated pair or supply a legacy Wrangler config.",
            project_root.display()
        );
    }

    fn command_name(self) -> &'static str {
        match self {
            Self::Wrangler => "wrangler dev",
            Self::Cf => "cf dev",
        }
    }

    fn tooling_hint(self) -> &'static str {
        match self {
            Self::Wrangler => "Make sure pnpm and Wrangler are installed (pnpm add -D wrangler).",
            Self::Cf => "Install pnpm and the Cloudflare CLI in this project (pnpm add -D cf), and use a Node.js version and Wrangler delegate supported by cf.",
        }
    }
}

/// True when CLI/config precedence selected an adapter-mode preview directory
/// other than the built-in default `dist`. The Cloudflare configuration
/// controls the served directory, so the caller warns on divergence.
fn adapter_outdir_diverges_from_default(outdir: &Path) -> bool {
    outdir != Path::new("dist")
}

async fn run_cloudflare_preview(
    launcher: CloudflareLauncher,
    project_root: &Path,
    host: &str,
    port: u16,
) -> Result<()> {
    if launcher == CloudflareLauncher::Wrangler {
        ensure_wrangler_version(project_root).await?;
    }

    let command = launcher.command_name();
    output::info(format!(
        "preview: adapter mode — handing off to {command} (host {host}, port {port})"
    ));

    let outcome = supervise(
        build_cloudflare_command(launcher, project_root, host, port),
        SuperviseOptions::default(),
    )
    .await
    .map_err(|error| {
        if error.to_string() == "spawn supervised process" {
            error.context(format!(
                "failed to spawn `pnpm exec {command}`. {}",
                launcher.tooling_hint()
            ))
        } else {
            error
        }
    })?;
    cloudflare_result(launcher, outcome)
}

fn cloudflare_result(launcher: CloudflareLauncher, outcome: SupervisedOutcome) -> Result<()> {
    if let Some(signal) = outcome.forwarded {
        return Err(crate::SilentExit(128 + signal).into());
    }
    let command = launcher.command_name();
    match outcome.exit {
        ExitKind::Exited(0) => Ok(()),
        ExitKind::Exited(code) if launcher == CloudflareLauncher::Cf => {
            anyhow::bail!(
                "{command} exited with status {code}. {}",
                launcher.tooling_hint()
            )
        }
        ExitKind::Exited(code) => {
            anyhow::bail!("{command} exited with status exit status: {code}")
        }
        ExitKind::Signaled(signal) if is_shutdown_signal(signal) => {
            Err(crate::SilentExit(128 + signal).into())
        }
        ExitKind::Signaled(signal) => {
            anyhow::bail!("{command} exited with status signal: {signal}")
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

fn missing_cloudflare_config(project_root: &Path) -> anyhow::Error {
    anyhow::anyhow!(
        "preview: adapter mode requires a Cloudflare config at the project root \
         ({names}, or both {CLOUDFLARE_TYPED_CONFIG} and {WRANGLER_TYPED_CONFIG}), \
         but none was found in {root}.\n\
         \n\
         Minimal example (wrangler.toml):\n\
         \n\
         main = \"./dist/_worker.js\"\n\
         compatibility_date = \"2024-12-01\"\n\
         compatibility_flags = [\"nodejs_compat\"]\n\
         \n\
         [assets]\n\
         directory = \"./dist\"\n\
         \n\
         See https://github.com/Takazudo/zudo-front-builder/blob/main/docs/src/content/docs/guides/ssr-and-cloudflare-bindings.mdx \
         for the full SSR & Cloudflare bindings guide.",
        names = WRANGLER_CONFIG_FILENAMES.join(" | "),
        root = project_root.display(),
    );
}

/// Run `pnpm exec wrangler --version` and gate on
/// [`EXPECTED_WRANGLER_VERSION`] as the **minimum supported version**
/// (issue 2379 relaxed this from an exact-equality pin, which broke
/// every consumer on a routine wrangler bump):
///
/// - equal to the baseline → silent pass;
/// - newer, same major → info line, proceed;
/// - newer major → warning (untested), proceed;
/// - below the baseline → hard error with consumer-actionable guidance;
/// - unparseable version → warning, proceed (fail open — only a
///   positively known below-minimum version fails closed).
///
/// The mapping lives in the pure [`action_for_wrangler_version`] seam;
/// this wrapper only owns the subprocess. Skipped entirely when
/// [`SKIP_WRANGLER_VERSION_CHECK_ENV`] is set to a truthy value.
async fn ensure_wrangler_version(project_root: &Path) -> Result<()> {
    if env_truthy(SKIP_WRANGLER_VERSION_CHECK_ENV, |name| {
        std::env::var(name).ok()
    }) {
        return Ok(());
    }

    let output = tokio::process::Command::new(PNPM_PROGRAM)
        .arg("exec")
        .arg("wrangler")
        .arg("--version")
        .current_dir(project_root)
        .output()
        .await
        .context(
            "failed to spawn `pnpm exec wrangler --version` for the wrangler version gate \
             — make sure pnpm and wrangler are installed in this project",
        )?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!(
            "`pnpm exec wrangler --version` exited with status {}: {}",
            output.status,
            stderr.trim()
        );
    }

    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    match action_for_wrangler_version(&stdout, EXPECTED_WRANGLER_VERSION) {
        WranglerVersionAction::ContinueSilent => Ok(()),
        WranglerVersionAction::ContinueInfo(msg) => {
            output::info(msg);
            Ok(())
        }
        WranglerVersionAction::ContinueWarn(msg) => {
            output::warn(msg);
            Ok(())
        }
        WranglerVersionAction::Fail(msg) => Err(anyhow::anyhow!(msg)),
    }
}

/// How the reported wrangler version relates to zfb's tested baseline
/// ([`EXPECTED_WRANGLER_VERSION`]). Produced by
/// [`classify_wrangler_version`]; consumed by
/// [`action_for_wrangler_version`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WranglerVersionVerdict {
    /// Same version as the baseline (build metadata ignored).
    Match,
    /// Newer than the baseline within the same major.
    NewerSameMajor,
    /// A major version beyond the baseline's.
    NewerMajor,
    /// Older than the baseline — the only fail-closed verdict.
    BelowMinimum,
    /// Not a `MAJOR.MINOR.PATCH[-pre][+build]` shape we can order.
    Unparseable,
}

/// What the preview pre-flight should do about a version verdict.
/// A dedicated enum (rather than acting inline) so tests can prove
/// that newer/unparseable versions actually *continue* and that the
/// right severity and message are selected — not just that
/// classification is correct.
#[derive(Debug, Clone, PartialEq, Eq)]
enum WranglerVersionAction {
    ContinueSilent,
    ContinueInfo(String),
    ContinueWarn(String),
    Fail(String),
}

/// Parse `MAJOR.MINOR.PATCH[-prerelease][+build]` into its numeric core
/// triple plus a has-prerelease flag. Build metadata (`+…`) is ordering
/// noise per semver and is stripped; an empty prerelease (`4.85.0-`) or
/// a fourth core segment (`4.85.0.1`) is malformed and returns `None`.
/// Deliberately hand-rolled — a 3-tuple compare does not justify a
/// `semver` crate dependency (the workspace carries none).
fn parse_semver_lite(version: &str) -> Option<(u64, u64, u64, bool)> {
    let without_build = version.split_once('+').map_or(version, |(v, _)| v);
    let (core, prerelease) = match without_build.split_once('-') {
        Some((_, "")) => return None,
        Some((core, _)) => (core, true),
        None => (without_build, false),
    };
    let mut parts = core.split('.');
    let (maj, min, patch) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let number = |s: &str| -> Option<u64> {
        if s.is_empty() || !s.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        s.parse().ok()
    };
    Some((number(maj)?, number(min)?, number(patch)?, prerelease))
}

/// Order `reported` against the `baseline` (minimum supported version).
/// A prerelease sorts below its own bare triple (semver spec item 11),
/// so `4.85.0-rc.1` is [`WranglerVersionVerdict::BelowMinimum`] against
/// baseline `4.85.0` while `5.0.0-rc.1` is still
/// [`WranglerVersionVerdict::NewerMajor`] — the core triple wins first.
fn classify_wrangler_version(reported: &str, baseline: &str) -> WranglerVersionVerdict {
    let Some((r_maj, r_min, r_patch, r_pre)) = parse_semver_lite(reported) else {
        return WranglerVersionVerdict::Unparseable;
    };
    let Some((b_maj, b_min, b_patch, b_pre)) = parse_semver_lite(baseline) else {
        // The baseline is a compile-time constant; failing to parse it
        // is a zfb bug, not a consumer state — fail open like any other
        // unorderable input rather than punishing the consumer.
        return WranglerVersionVerdict::Unparseable;
    };
    // Key = (core triple, is_release) so that a bare release outranks a
    // prerelease of the same triple.
    let reported_key = ((r_maj, r_min, r_patch), !r_pre);
    let baseline_key = ((b_maj, b_min, b_patch), !b_pre);
    match reported_key.cmp(&baseline_key) {
        std::cmp::Ordering::Equal => WranglerVersionVerdict::Match,
        std::cmp::Ordering::Less => WranglerVersionVerdict::BelowMinimum,
        std::cmp::Ordering::Greater if r_maj > b_maj => WranglerVersionVerdict::NewerMajor,
        std::cmp::Ordering::Greater => WranglerVersionVerdict::NewerSameMajor,
    }
}

/// The pure parse → classify → act seam behind
/// [`ensure_wrangler_version`]: take the raw `pnpm exec wrangler
/// --version` stdout and decide what the pre-flight does. Only
/// [`WranglerVersionVerdict::BelowMinimum`] fails closed; every other
/// non-match continues with a message, because the baseline is a tested
/// minimum, not a real known incompatibility (issue 2379) — failing
/// closed on newer or unparseable output is exactly the dead end that
/// issue reports. The failure message must stay actionable *for a
/// consumer project*: it names their own `package.json`, never a file
/// inside the zfb repository.
fn action_for_wrangler_version(stdout: &str, baseline: &str) -> WranglerVersionAction {
    let Some(reported) = parse_wrangler_version(stdout) else {
        return WranglerVersionAction::ContinueWarn(format!(
            "preview: could not parse a wrangler version from `pnpm exec wrangler --version` \
             output: {raw:?} — proceeding anyway (zfb's tested baseline is `{baseline}`). \
             Set {env}=1 to silence this gate if wrangler's output format has changed.",
            raw = stdout.trim(),
            env = SKIP_WRANGLER_VERSION_CHECK_ENV,
        ));
    };
    match classify_wrangler_version(&reported, baseline) {
        WranglerVersionVerdict::Match => WranglerVersionAction::ContinueSilent,
        WranglerVersionVerdict::NewerSameMajor => WranglerVersionAction::ContinueInfo(format!(
            "preview: wrangler `{reported}` is newer than zfb's tested baseline `{baseline}` — \
             proceeding."
        )),
        WranglerVersionVerdict::NewerMajor => WranglerVersionAction::ContinueWarn(format!(
            "preview: wrangler `{reported}` is a major version beyond zfb's tested baseline \
             `{baseline}` — untested, preview may break. Pin `wrangler` to `{baseline}` in this \
             project's package.json if it does."
        )),
        WranglerVersionVerdict::BelowMinimum => WranglerVersionAction::Fail(format!(
            "wrangler `{reported}` is below zfb's minimum supported version `{baseline}`. \
             Update the `wrangler` entry in this project's package.json to at least `{baseline}` \
             (e.g. `pnpm add -D wrangler@^{baseline}`), then run `pnpm install`. To bypass this \
             gate temporarily, set {env}=1 (not recommended for steady-state use).",
            env = SKIP_WRANGLER_VERSION_CHECK_ENV,
        )),
        WranglerVersionVerdict::Unparseable => WranglerVersionAction::ContinueWarn(format!(
            "preview: could not interpret wrangler version `{reported}` (zfb's tested baseline \
             is `{baseline}`) — proceeding anyway. Set {env}=1 to silence this gate if \
             wrangler's version format has changed.",
            env = SKIP_WRANGLER_VERSION_CHECK_ENV,
        )),
    }
}

/// Extract a semver-shaped version string from `wrangler --version`'s
/// banner. The current banner is roughly ` ⛅️ wrangler 4.85.0` — we
/// look for a version-shaped token *immediately following* a literal
/// `wrangler` token. A leading `v` (e.g. `v4.85.0`) is stripped,
/// since other CLIs in the ecosystem emit that prefix even though
/// wrangler does not today — keeping the parser tolerant future-proofs
/// against an upstream banner reshuffle.
///
/// Fallback: when the output contains no `wrangler` literal but
/// consists of **exactly one token** that is version-shaped (e.g. a
/// bare-version CI shim that prints just `4.85.0`), that token is
/// accepted. The fallback is intentionally narrow — a broad "first
/// version-shaped token in any output" rule can match an unrelated
/// version string (e.g. a copyright year `2024.10.0`) in multi-token
/// output that lacks a `wrangler` label, feeding the version gate a
/// number wrangler never reported.
///
/// Returns `None` if no token matches, which the caller treats as an
/// unparseable banner (warn + continue — see
/// [`action_for_wrangler_version`]).
fn parse_wrangler_version(stdout: &str) -> Option<String> {
    let tokens: Vec<&str> = stdout.split_whitespace().collect();

    // First pass: prefer a version-shaped token that immediately
    // follows a literal `wrangler` token. This anchors the match to
    // the banner's actual wrangler-version field.
    for window in tokens.windows(2) {
        if let [prev, candidate] = window {
            if prev
                .trim_matches(|c: char| !c.is_ascii_alphanumeric())
                .eq_ignore_ascii_case("wrangler")
            {
                if let Some(v) = version_shape(candidate) {
                    return Some(v);
                }
            }
        }
    }

    // Narrow fallback: accept a bare-version shim that prints a single
    // version-shaped token and nothing else. Refusing to scan multi-token
    // output avoids false positives (e.g. copyright years, pre-release
    // annotations) that would feed the version gate a number wrangler
    // never reported.
    if tokens.len() == 1 {
        if let Some(v) = version_shape(tokens[0]) {
            return Some(v);
        }
    }

    None
}

/// Return `Some(version_string)` if `raw_token`'s body matches
/// `MAJOR.MINOR.PATCH...`. Strips a leading `v` and surrounding
/// non-alphanumerics. Returns the body without the `v` prefix.
fn version_shape(raw_token: &str) -> Option<String> {
    let token = raw_token.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    let body = token.strip_prefix('v').unwrap_or(token);
    let mut parts = body.splitn(3, '.');
    let (Some(maj), Some(min), Some(patch)) = (parts.next(), parts.next(), parts.next()) else {
        return None;
    };
    if maj.chars().all(|c| c.is_ascii_digit())
        && min.chars().all(|c| c.is_ascii_digit())
        && !maj.is_empty()
        && !min.is_empty()
        && !patch.is_empty()
        && patch.chars().next().is_some_and(|c| c.is_ascii_digit())
    {
        Some(body.to_string())
    } else {
        None
    }
}

/// Treat `1`, `true`, `yes` (case-insensitive) as truthy. Anything else
/// — including unset / missing — is falsy. The lookup is delegated to
/// `getter` so tests can drive the function without touching process
/// environment (which is `unsafe` under Rust 2024).
fn env_truthy<F>(name: &str, getter: F) -> bool
where
    F: Fn(&str) -> Option<String>,
{
    match getter(name) {
        Some(v) => matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"),
        None => false,
    }
}

fn build_cloudflare_command(
    launcher: CloudflareLauncher,
    project_root: &Path,
    host: &str,
    port: u16,
) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(PNPM_PROGRAM);
    cmd.arg("exec");
    match launcher {
        CloudflareLauncher::Wrangler => {
            cmd.args(["wrangler", "dev", "--port"])
                .arg(port.to_string());
            if host != DEFAULT_PREVIEW_HOST {
                cmd.args(["--ip", host]);
            }
        }
        CloudflareLauncher::Cf => {
            let ip = if host == DEFAULT_PREVIEW_HOST {
                "127.0.0.1"
            } else {
                host
            };
            cmd.args(["cf", "dev", "--", "--local", "--ip", ip, "--port"])
                .arg(port.to_string());
        }
    }
    cmd.current_dir(project_root);
    cmd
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
    fn wrangler_outcome_maps_exits_and_signals() {
        let outcome = |exit, forwarded| SupervisedOutcome { exit, forwarded };
        assert!(cloudflare_result(
            CloudflareLauncher::Wrangler,
            outcome(ExitKind::Exited(0), None)
        )
        .is_ok());
        let error = cloudflare_result(
            CloudflareLauncher::Wrangler,
            outcome(ExitKind::Exited(7), None),
        )
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("wrangler dev exited with status"));
        assert!(error.downcast_ref::<crate::SilentExit>().is_none());

        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            for exit in [
                ExitKind::Exited(0),
                ExitKind::Exited(7),
                ExitKind::Signaled(signal),
            ] {
                let error =
                    cloudflare_result(CloudflareLauncher::Wrangler, outcome(exit, Some(signal)))
                        .unwrap_err();
                assert_eq!(
                    error.downcast_ref::<crate::SilentExit>().unwrap().0,
                    128 + signal
                );
            }
            let error = cloudflare_result(
                CloudflareLauncher::Wrangler,
                outcome(ExitKind::Signaled(signal), None),
            )
            .unwrap_err();
            assert_eq!(
                error.downcast_ref::<crate::SilentExit>().unwrap().0,
                128 + signal
            );
        }
        for signal in [libc::SIGKILL, libc::SIGSEGV] {
            let error = cloudflare_result(
                CloudflareLauncher::Wrangler,
                outcome(ExitKind::Signaled(signal), None),
            )
            .unwrap_err();
            assert!(error
                .to_string()
                .contains("wrangler dev exited with status"));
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

    #[test]
    fn prefers_generated_route_spelling_and_preserves_redirect_url() {
        let dist = tempfile::tempdir().unwrap();
        for (directory, contents) in [
            ("a%20b", "generated"),
            ("a b", "public"),
            ("only public", "public"),
        ] {
            let directory = dist.path().join(directory);
            fs::create_dir(&directory).unwrap();
            fs::write(directory.join("index.html"), contents).unwrap();
        }
        assert_eq!(
            resolve_static(dist.path(), "/a%20b/"),
            Resolution::File(dist.path().join("a%20b/index.html"))
        );
        assert_eq!(
            resolve_static(dist.path(), "/only%20public"),
            Resolution::Redirect("/only%20public/".into())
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

    // ---- adapter-mode wiring (no actual spawn) -----------------------

    #[test]
    fn wrangler_command_uses_pnpm_exec_with_port() {
        let project_root = Path::new("/tmp/proj");
        // Default host: no `--ip` is threaded, so the invocation is unchanged.
        let cmd = build_cloudflare_command(
            CloudflareLauncher::Wrangler,
            project_root,
            DEFAULT_PREVIEW_HOST,
            8788,
        );

        let std_cmd = cmd.as_std();
        let expected_program = if cfg!(windows) { "pnpm.cmd" } else { "pnpm" };
        assert_eq!(std_cmd.get_program(), expected_program);

        let args: Vec<&std::ffi::OsStr> = std_cmd.get_args().collect();
        // Expect: exec wrangler dev --port <port> — no positional outdir;
        // wrangler discovers the config from cwd (project_root).
        assert_eq!(args[0], "exec");
        assert_eq!(args[1], "wrangler");
        assert_eq!(args[2], "dev");
        assert_eq!(args[3], "--port");
        assert_eq!(args[4], "8788");
        assert!(
            !args.iter().any(|a| *a == "--ip"),
            "default host must not thread --ip"
        );
        assert!(
            !args.iter().any(|a| *a == "pages"),
            "must use the Workers `wrangler dev` shape, not `wrangler pages dev`"
        );

        assert_eq!(std_cmd.get_current_dir(), Some(project_root));
    }

    #[test]
    fn wrangler_command_threads_user_supplied_port() {
        // `--port` must reflect whatever resolve_port produced — so
        // overriding from the CLI propagates all the way through.
        let cmd = build_cloudflare_command(
            CloudflareLauncher::Wrangler,
            Path::new("/x"),
            DEFAULT_PREVIEW_HOST,
            9000,
        );
        let args: Vec<String> = cmd
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let port_idx = args
            .iter()
            .position(|a| a == "--port")
            .expect("--port must be present");
        assert_eq!(args[port_idx + 1], "9000");
    }

    #[test]
    fn wrangler_command_threads_ip_for_non_default_host() {
        // A non-default host (e.g. 0.0.0.0) must thread `--ip <host>` so the
        // adapter preview is reachable on the LAN, matching static-mode --host.
        let cmd = build_cloudflare_command(
            CloudflareLauncher::Wrangler,
            Path::new("/x"),
            "0.0.0.0",
            9000,
        );
        let args: Vec<String> = cmd
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let ip_idx = args
            .iter()
            .position(|a| a == "--ip")
            .expect("--ip must be present for a non-default host");
        assert_eq!(args[ip_idx + 1], "0.0.0.0");
    }

    // ---- adapter-mode outdir divergence warning ------------------------

    #[test]
    fn adapter_outdir_default_dist_stays_silent() {
        let selected = resolve_outdir_arg(None, Path::new("dist"));
        assert!(!adapter_outdir_diverges_from_default(&selected));
    }

    #[test]
    fn adapter_outdir_custom_config_triggers_warning() {
        let selected = resolve_outdir_arg(None, Path::new("configured-out"));
        assert!(adapter_outdir_diverges_from_default(&selected));
    }

    #[test]
    fn adapter_outdir_custom_cli_triggers_warning() {
        let selected =
            resolve_outdir_arg(Some(PathBuf::from("cli-out")), Path::new("configured-out"));
        assert!(adapter_outdir_diverges_from_default(&selected));
    }

    #[test]
    fn adapter_outdir_explicit_cli_dist_over_custom_config_stays_silent() {
        let selected = resolve_outdir_arg(Some(PathBuf::from("dist")), Path::new("configured-out"));
        assert!(!adapter_outdir_diverges_from_default(&selected));
    }

    #[test]
    fn typed_command_forwards_local_runtime_flags() {
        let project_root = Path::new("/tmp/proj");
        for (host, ip) in [(DEFAULT_PREVIEW_HOST, "127.0.0.1"), ("0.0.0.0", "0.0.0.0")] {
            let cmd = build_cloudflare_command(CloudflareLauncher::Cf, project_root, host, 8788);
            let cmd = cmd.as_std();
            assert_eq!(cmd.get_program(), PNPM_PROGRAM);
            assert_eq!(cmd.get_current_dir(), Some(project_root));
            assert_eq!(
                cmd.get_args().collect::<Vec<_>>(),
                ["exec", "cf", "dev", "--", "--local", "--ip", ip, "--port", "8788"]
            );
        }
    }

    #[test]
    fn all_legacy_names_take_precedence_over_the_typed_pair() {
        for name in WRANGLER_CONFIG_FILENAMES {
            let dir = TempDir::new().unwrap();
            fs::write(dir.path().join(name), "").unwrap();
            assert_eq!(
                CloudflareLauncher::discover(dir.path()).unwrap(),
                CloudflareLauncher::Wrangler
            );
            for typed in [CLOUDFLARE_TYPED_CONFIG, WRANGLER_TYPED_CONFIG] {
                fs::write(dir.path().join(typed), "").unwrap();
            }
            assert_eq!(
                CloudflareLauncher::discover(dir.path()).unwrap(),
                CloudflareLauncher::Wrangler
            );
        }
    }

    #[test]
    fn typed_pair_selects_cf() {
        let dir = TempDir::new().unwrap();
        for typed in [CLOUDFLARE_TYPED_CONFIG, WRANGLER_TYPED_CONFIG] {
            fs::write(dir.path().join(typed), "").unwrap();
        }
        assert_eq!(
            CloudflareLauncher::discover(dir.path()).unwrap(),
            CloudflareLauncher::Cf
        );
    }

    #[test]
    fn incomplete_typed_config_names_the_missing_companion() {
        for (present, missing) in [
            (CLOUDFLARE_TYPED_CONFIG, WRANGLER_TYPED_CONFIG),
            (WRANGLER_TYPED_CONFIG, CLOUDFLARE_TYPED_CONFIG),
        ] {
            let dir = TempDir::new().unwrap();
            fs::write(dir.path().join(present), "").unwrap();
            let error = CloudflareLauncher::discover(dir.path())
                .unwrap_err()
                .to_string();
            assert!(
                error.contains(&format!("missing its companion {missing}")),
                "{error}"
            );
        }
    }

    #[test]
    fn missing_config_explains_both_layouts() {
        let dir = TempDir::new().unwrap();
        let message = CloudflareLauncher::discover(dir.path())
            .unwrap_err()
            .to_string();
        for name in WRANGLER_CONFIG_FILENAMES
            .into_iter()
            .chain([CLOUDFLARE_TYPED_CONFIG, WRANGLER_TYPED_CONFIG])
        {
            assert!(message.contains(name), "{message}");
        }
        assert!(
            message.contains("[assets]") && message.contains("directory = \"./dist\""),
            "{message}"
        );
        assert!(message.contains("ssr-and-cloudflare-bindings"), "{message}");
    }

    // ---- wrangler version-gate parser --------------------------------

    #[test]
    fn parse_wrangler_version_extracts_pinned_format() {
        // The exact banner shape `wrangler --version` prints today.
        let stdout = " ⛅️ wrangler 4.85.0\n";
        assert_eq!(
            parse_wrangler_version(stdout).as_deref(),
            Some("4.85.0"),
            "must extract `4.85.0` from the canonical banner",
        );
    }

    #[test]
    fn parse_wrangler_version_handles_bare_version_line() {
        // Some CI environments / shims may print just the bare version.
        assert_eq!(
            parse_wrangler_version("4.85.0\n").as_deref(),
            Some("4.85.0"),
        );
    }

    #[test]
    fn parse_wrangler_version_strips_leading_v_prefix() {
        // Wrangler doesn't emit a leading `v` today, but other CLIs in
        // the ecosystem do — strip it so the version gate downstream
        // still sees `4.85.0` even if upstream changes its banner.
        assert_eq!(
            parse_wrangler_version("⛅ wrangler v4.85.0").as_deref(),
            Some("4.85.0"),
        );
    }

    #[test]
    fn parse_wrangler_version_handles_prerelease_suffix() {
        // We accept any token whose head matches `MAJOR.MINOR.PATCH…`,
        // which lets prereleases round-trip through the parser. The
        // classification downstream (`classify_wrangler_version`) is
        // what orders them — the parser's job is only extraction.
        assert_eq!(
            parse_wrangler_version("⛅ wrangler 5.0.0-rc.1").as_deref(),
            Some("5.0.0-rc.1"),
        );
    }

    #[test]
    fn parse_wrangler_version_returns_none_on_unrecognised_output() {
        assert_eq!(parse_wrangler_version("hello world\n"), None);
        assert_eq!(parse_wrangler_version(""), None);
        // Two-segment "version" (e.g. `4.85`) is not a valid semver
        // shape — we require all three of MAJOR.MINOR.PATCH.
        assert_eq!(parse_wrangler_version("wrangler 4.85"), None);
    }

    #[test]
    fn parse_wrangler_version_prefers_token_after_wrangler_literal() {
        // Defensive: if a banner mentions a version-shaped string
        // before `wrangler 4.85.0` (a copyright date, a prerelease
        // remark, etc.), the version after the literal `wrangler`
        // token must win — not the first version-shaped token.
        let stdout = "Copyright 2024.10.0 Cloudflare. ⛅️ wrangler 4.85.0";
        assert_eq!(
            parse_wrangler_version(stdout).as_deref(),
            Some("4.85.0"),
            "must anchor on the token immediately after `wrangler`",
        );
    }

    #[test]
    fn parse_wrangler_version_falls_back_when_no_wrangler_literal() {
        // No `wrangler` token in the banner — narrow fallback accepts a
        // single-token output (bare-version shim) and nothing else.
        assert_eq!(
            parse_wrangler_version("4.85.0\n").as_deref(),
            Some("4.85.0"),
        );
    }

    #[test]
    fn parse_wrangler_version_returns_none_for_multi_token_no_wrangler_label() {
        // A multi-token output with version-shaped strings but no `wrangler`
        // label must return None rather than matching an unrelated token (e.g.
        // a copyright year). Previously the broad fallback would have returned
        // "2024.10.0" here, feeding the version gate a number wrangler never
        // reported.
        let stdout = "Copyright 2024.10.0 Cloudflare.";
        assert_eq!(
            parse_wrangler_version(stdout),
            None,
            "must not match a version-shaped token in multi-token output without a wrangler label",
        );
    }

    // ---- wrangler version-gate classification (issue 2379) -----------

    #[test]
    fn classify_matches_equal_version_and_ignores_build_metadata() {
        use WranglerVersionVerdict::*;
        assert_eq!(classify_wrangler_version("4.85.0", "4.85.0"), Match);
        // Build metadata is ordering noise per semver — `+build.1` still
        // matches the bare baseline.
        assert_eq!(classify_wrangler_version("4.85.0+build.1", "4.85.0"), Match);
    }

    #[test]
    fn classify_newer_same_major_covers_patch_and_minor_drift() {
        use WranglerVersionVerdict::*;
        assert_eq!(
            classify_wrangler_version("4.85.1", "4.85.0"),
            NewerSameMajor
        );
        // The observed real-world case from issue 2379: 36 releases of
        // routine drift past the baseline.
        assert_eq!(
            classify_wrangler_version("4.121.0", "4.85.0"),
            NewerSameMajor
        );
    }

    #[test]
    fn classify_newer_major_including_its_prereleases() {
        use WranglerVersionVerdict::*;
        assert_eq!(classify_wrangler_version("5.0.0", "4.85.0"), NewerMajor);
        // A prerelease of a NEWER core is still newer than the baseline —
        // the core triple wins before the prerelease flag is considered.
        assert_eq!(
            classify_wrangler_version("5.0.0-rc.1", "4.85.0"),
            NewerMajor
        );
    }

    #[test]
    fn classify_below_minimum_covers_patch_minor_and_major() {
        use WranglerVersionVerdict::*;
        assert_eq!(classify_wrangler_version("1.2.2", "1.2.3"), BelowMinimum);
        assert_eq!(classify_wrangler_version("4.84.9", "4.85.0"), BelowMinimum);
        assert_eq!(classify_wrangler_version("3.99.9", "4.85.0"), BelowMinimum);
    }

    #[test]
    fn classify_same_triple_prerelease_is_below_minimum() {
        // Semver spec item 11: a prerelease orders below its own bare
        // triple, so `4.85.0-rc.1` is older than the `4.85.0` baseline.
        assert_eq!(
            classify_wrangler_version("4.85.0-rc.1", "4.85.0"),
            WranglerVersionVerdict::BelowMinimum
        );
    }

    #[test]
    fn classify_malformed_versions_are_unparseable() {
        use WranglerVersionVerdict::*;
        assert_eq!(
            classify_wrangler_version("4.85.0foo", "4.85.0"),
            Unparseable
        );
        // A fourth core segment is not a semver shape we can order.
        assert_eq!(classify_wrangler_version("4.85.0.1", "4.85.0"), Unparseable);
        // Empty prerelease is malformed.
        assert_eq!(classify_wrangler_version("4.85.0-", "4.85.0"), Unparseable);
    }

    // ---- wrangler version-gate verdict → action mapping --------------

    #[test]
    fn action_match_continues_silently() {
        assert_eq!(
            action_for_wrangler_version("⛅️ wrangler 4.85.0", "4.85.0"),
            WranglerVersionAction::ContinueSilent
        );
    }

    #[test]
    fn action_observed_newer_banner_continues_with_info() {
        // The exact real-world banner from issue 2379 — the case the old
        // exact-equality gate wrongly hard-failed. Must CONTINUE (info),
        // proving the end-to-end parse → classify → act path.
        let action = action_for_wrangler_version("⛅️ wrangler 4.121.0", "4.85.0");
        let WranglerVersionAction::ContinueInfo(msg) = action else {
            panic!("wrangler 4.121.0 must continue with info, got {action:?}");
        };
        assert!(
            msg.contains("4.121.0") && msg.contains("4.85.0"),
            "info line must name both versions, got: {msg}"
        );
    }

    #[test]
    fn action_newer_major_continues_with_warning() {
        let action = action_for_wrangler_version("⛅️ wrangler 5.2.0", "4.85.0");
        let WranglerVersionAction::ContinueWarn(msg) = action else {
            panic!("a newer major must continue with a warning, got {action:?}");
        };
        assert!(
            msg.contains("5.2.0") && msg.contains("4.85.0"),
            "warning must name both versions, got: {msg}"
        );
    }

    #[test]
    fn action_unparseable_banner_continues_with_warning() {
        // No version token at all — fail open with a warning rather than
        // recreating the issue-2379 dead end on a banner reshuffle.
        let action = action_for_wrangler_version("hello world\n", "4.85.0");
        assert!(
            matches!(action, WranglerVersionAction::ContinueWarn(_)),
            "unparseable output must continue with a warning, got {action:?}"
        );
    }

    #[test]
    fn action_below_minimum_fails_with_consumer_actionable_message() {
        let action = action_for_wrangler_version("⛅️ wrangler 4.84.0", "4.85.0");
        let WranglerVersionAction::Fail(msg) = action else {
            panic!("below-minimum must fail closed, got {action:?}");
        };
        // The message must be actionable for a CONSUMER project: their
        // own package.json and the escape hatch…
        assert!(
            msg.contains("package.json"),
            "failure must point at the consumer's package.json, got: {msg}"
        );
        assert!(
            msg.contains("pnpm add -D wrangler@^4.85.0"),
            "failure must give a concrete upgrade command, got: {msg}"
        );
        assert!(
            msg.contains(SKIP_WRANGLER_VERSION_CHECK_ENV),
            "failure must mention the skip env escape hatch, got: {msg}"
        );
        // …and must NOT send them into the zfb repository — the exact
        // dead end issue 2379 reports.
        assert!(
            !msg.contains("zfb-toolchain-pins") && !msg.contains("CONTRIBUTING.md"),
            "failure must not reference zfb-internal files, got: {msg}"
        );
    }

    #[test]
    fn env_truthy_recognises_common_truthy_values() {
        let key = "ZFB_TEST_ENV_TRUTHY_KEY";
        for (value, expected) in [
            ("1", true),
            ("true", true),
            ("TRUE", true),
            ("yes", true),
            ("0", false),
            ("false", false),
            ("", false),
            ("nope", false),
        ] {
            // Drive `env_truthy` via an injected getter rather than
            // mutating the real process environment. `set_var` is
            // `unsafe` under Rust 2024 because it races other threads
            // reading the env table.
            let v = value.to_string();
            assert_eq!(
                env_truthy(key, |_| Some(v.clone())),
                expected,
                "value = {value:?}",
            );
        }
        // Unset = no value returned by the getter.
        assert!(!env_truthy(key, |_| None), "unset env var must be falsy",);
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
